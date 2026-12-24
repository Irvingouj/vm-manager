//! Text of the installation's (blackbox/CONTRACT.md, "The tool: Every
//! command"): what one User wrote (a description, a contact, a name, a
//! refusal's message) must not move the cursor, recolour or hide text on
//! another's terminal.
//!
//! Everything the tool shows that came from the installation is read as a
//! [`Theirs`]. Its only way into words is [`fmt::Display`], which prints
//! every control character (C0, DEL and C1, the line end included) and every
//! bidirectional mark or override ([`is_escaped`]) as
//! `\u{<hex>}`. Its JSON form (`Serialize`) is the text itself, which JSON
//! escapes as JSON does; the tool's `json_line` escapes the rest of what
//! [`is_escaped`] names. Its raw text is handed out for JSON only ([`Theirs::for_json`]), never for printing.

use std::fmt::{self, Write as _};

use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(transparent)]
pub struct Theirs(String);

impl Theirs {
    /// The text as it is, for writing it into JSON (which escapes it as JSON
    /// does, and [`super::json_line`] the rest): never for words.
    pub(super) fn for_json(&self) -> &str {
        &self.0
    }
}

impl From<String> for Theirs {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl From<&str> for Theirs {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

/// A name the installation's answer gave, typed: still `Theirs`, since a Group
/// or a User id may hold a bidirectional mark, which is printed escaped.
impl From<&crate::resource_name::ResourceName> for Theirs {
    fn from(name: &crate::resource_name::ResourceName) -> Self {
        Self::from(name.as_str())
    }
}

impl From<&crate::resource_name::Group> for Theirs {
    fn from(group: &crate::resource_name::Group) -> Self {
        Self::from(group.as_str())
    }
}

impl From<&crate::user::UserId> for Theirs {
    fn from(id: &crate::user::UserId) -> Self {
        Self::from(id.as_str())
    }
}

/// Whether `c` is printed escaped rather than as itself, in words and in
/// JSON alike: a control character (C0, DEL, C1, the line end included), or
/// a bidirectional mark or override (U+061C, U+200E, U+200F, U+202A to
/// U+202E, U+2066 to U+2069), which can make text read in another order
/// than it is.
pub fn is_escaped(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

impl fmt::Display for Theirs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in self.0.chars() {
            if is_escaped(c) {
                write!(f, "\\u{{{:x}}}", u32::from(c))?;
            } else {
                f.write_char(c)?;
            }
        }
        Ok(())
    }
}
