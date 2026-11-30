//! SQL text that has a hole in it (AGENTS.md, Rust rule 30; ADR 0038).
//!
//! A statement's text is a literal, a `concat!` of literals and the crate's
//! SQL macros ([`rfc3339!`](super::rfc3339) and the few beside the
//! statements that use them), a [`Statement`] or a [`Verbatim`]. A value is a
//! bind parameter (`$1`). What Postgres takes no parameter for (a role, a
//! database, a schema, a table, a column, a password in `ALTER ROLE`, a number
//! in `SET`) goes into a [`Statement`] with [`sql!`], and only as:
//!
//! - an [`Ident`], which can be made only by quoting a name;
//! - a [`Literal`], which can be made only by quoting a text;
//! - an integer;
//! - a `&'static str` (a constant: a lifetime that no `String` has);
//! - another [`Statement`].
//!
//! A `String` or a `&str` that is not `'static` does not compile there: the
//! macro asks every argument for [`Piece`], which only these implement, and
//! reads its format string through `concat!`, where Rust does not capture a
//! variable by name, so every hole is an argument written in the call.
//!
//! SQL that a person wrote and the program only passes on (a Builder's test
//! rows, an Application's statement) is a [`Verbatim`], made by one named
//! constructor whose call sites `blackbox/tests/structure_sql.rs` counts.
//!
//! Quoting has its one home here: `Ident::quote` and `Literal::quote` for
//! what is sent to Postgres, `Ident::printable` and `Literal::printable` for
//! the text the Structure puller writes for a person to read.
//!
//! A [`Literal`] and a [`Statement`] may hold a password's verifier, so
//! neither prints, compares or is copied by `Clone`, and both are wiped when
//! dropped (`Zeroizing`). A statement is written once into a buffer of its
//! exact size (the pieces are measured first), so no half-grown copy of it is
//! left unwiped by a reallocation.

use std::fmt;

use zeroize::Zeroizing;

/// `c` as four upper-case hex digits (a control character's code is below
/// 0x100).
fn push_hex4(out: &mut String, c: char) {
    let byte = u8::try_from(u32::from(c)).unwrap_or(0);
    out.push_str(&crate::hex::encode(&[0, byte]).to_ascii_uppercase());
}

/// A writer that only counts the bytes written to it.
struct Measure(usize);

impl fmt::Write for Measure {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.0 = self.0.saturating_add(text.len());
        Ok(())
    }
}

/// What `write` writes, written once into a buffer of exactly its size: the
/// writing is done twice, the first time only to measure it.
fn written_with(write: impl Fn(&mut dyn fmt::Write) -> fmt::Result) -> Zeroizing<String> {
    let mut size = Measure(0);
    write(&mut size).ok();
    let mut out = Zeroizing::new(String::with_capacity(size.0));
    write(&mut *out).ok();
    out
}

/// A name that is quoted as an SQL identifier: in double quotes, with each
/// `"` doubled. Made only by [`Ident::quote`] (or [`Ident::printable`]).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Ident(String);

impl Ident {
    /// `name` as a Postgres identifier in double quotes: the crate's own
    /// `escape_identifier` (libpq's `PQescapeInternal`), which doubles each
    /// `"` and leaves a backslash and a NUL as they are (read from
    /// postgres-protocol 0.6.12, `escape/mod.rs`).
    pub(crate) fn quote(name: &str) -> Self {
        Self(postgres_protocol::escape::escape_identifier(name))
    }

    /// `name` as a quoted identifier for a text a person reads (the
    /// stand-in of a Structure): the same as [`Ident::quote`], and with a
    /// control character in the name, in the Unicode escape form (`U&".."`),
    /// so that no line end of a name's reaches the text raw.
    pub(crate) fn printable(name: &str) -> Self {
        if !name.chars().any(char::is_control) {
            return Self::quote(name);
        }
        let mut text = String::with_capacity(name.len().saturating_add(6));
        text.push_str("U&\"");
        for c in name.chars() {
            match c {
                '"' => text.push_str("\"\""),
                '\\' => text.push_str("\\\\"),
                c if c.is_control() => {
                    text.push('\\');
                    push_hex4(&mut text, c);
                }
                c => text.push(c),
            }
        }
        text.push('"');
        Self(text)
    }

    /// The quoted name as the inside of a string literal, each `'` doubled:
    /// for a statement that is itself the text of a literal (a `format('..')`
    /// inside a `DO` block).
    pub(crate) fn within_literal(&self) -> Statement {
        Statement(written_with(|out| {
            out.write_str(&self.0.replace('\'', "''"))
        }))
    }
}

impl fmt::Display for Ident {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Ident {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ident({})", self.0)
    }
}

/// A text that is quoted as an SQL string literal, for a statement that takes
/// no parameter (a utility statement: `ALTER ROLE .. PASSWORD`, a `SET`).
/// Made only by [`Literal::quote`] (or [`Literal::printable`]). It does not
/// print, compare or clone: it may be a password's verifier, and it is wiped
/// when dropped.
pub(crate) struct Literal(Zeroizing<String>);

impl Literal {
    /// `text` as a Postgres string literal, with each single quote doubled.
    /// Right only on a connection whose `standard_conforming_strings` is on
    /// (a backslash is then an ordinary character): every connection of the
    /// program's own sets it as a startup option
    /// ([`CONFORMING_STRINGS`](super::CONFORMING_STRINGS), in
    /// `DatabaseAddress::config`, the platform pool's options, the
    /// own-database provisioning and relay connections).
    /// Ours, and not the crate's `escape_literal`, which for a text holding a
    /// backslash writes ` E'..'` (a leading space, `E`, and each backslash
    /// doubled) where this writes `'..'` (read from postgres-protocol
    /// 0.6.12, `escape/mod.rs`): the statement's bytes would change. Written
    /// into a buffer of its exact size, with no `replace` (which would leave
    /// an unwiped copy of the text).
    pub(crate) fn quote(text: &str) -> Self {
        let quotes = text.matches('\'').count();
        let size = text.len().saturating_add(quotes).saturating_add(2);
        let mut out = Zeroizing::new(String::with_capacity(size));
        out.push('\'');
        for c in text.chars() {
            if c == '\'' {
                out.push('\'');
            }
            out.push(c);
        }
        out.push('\'');
        Self(out)
    }

    /// `text` as a string literal for a text a person reads: the same as
    /// [`Literal::quote`], and with a backslash or a control character in
    /// it, in the escape form (`E'..'`).
    pub(crate) fn printable(text: &str) -> Self {
        if !text.chars().any(|c| c.is_control() || c == '\\') {
            return Self::quote(text);
        }
        // Each character grows to six bytes at most (`\uXXXX`).
        let size = text.len().saturating_mul(6).saturating_add(3);
        let mut out = Zeroizing::new(String::with_capacity(size));
        out.push_str("E'");
        for c in text.chars() {
            match c {
                '\'' => out.push_str("''"),
                '\\' => out.push_str("\\\\"),
                c if c.is_control() => {
                    out.push_str("\\u");
                    push_hex4(&mut out, c);
                }
                c => out.push(c),
            }
        }
        out.push('\'');
        Self(out)
    }
}

impl fmt::Debug for Literal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Literal(..)")
    }
}

/// An SQL text with its holes filled by pieces that cannot be a free text:
/// made by [`sql!`], by [`Statement::join`] or by [`Statement::of`]. Its text
/// is read with [`Statement::sql`] to be sent. It does not print, compare or
/// clone: it may hold a [`Literal`] that is a password's verifier, and it is
/// wiped when dropped.
pub(crate) struct Statement(Zeroizing<String>);

impl Statement {
    /// What [`sql!`] makes of its format string and its pieces: only the
    /// macro calls it (`blackbox/tests/structure_sql.rs` holds that).
    #[doc(hidden)]
    pub(crate) fn __made(text: fmt::Arguments<'_>) -> Self {
        Self(written_with(|out| out.write_fmt(text)))
    }

    /// A statement that is a literal, for a place that asks for a
    /// [`Statement`].
    pub(crate) fn fixed(text: &'static str) -> Self {
        Self(written_with(|out| out.write_str(text)))
    }

    /// The text of one piece.
    pub(crate) fn of(piece: &impl Piece) -> Self {
        Self(written_with(|out| piece.write_to(out)))
    }

    /// `parts` one after the other, `separator` between them.
    pub(crate) fn join(separator: &'static str, parts: impl IntoIterator<Item = Self>) -> Self {
        let parts: Vec<Self> = parts.into_iter().collect();
        let mut size = Measure(0);
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                size.0 = size.0.saturating_add(separator.len());
            }
            size.0 = size.0.saturating_add(part.0.len());
        }
        let mut out = Zeroizing::new(String::with_capacity(size.0));
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                out.push_str(separator);
            }
            out.push_str(&part.0);
        }
        Self(out)
    }

    /// The text to send.
    pub(crate) fn sql(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Statement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Statement(..)")
    }
}

/// SQL that a person wrote and the program only passes on: a Builder's test
/// rows or `standin.sql`, an Application's statement, a statement Postgres
/// itself composed with its own quoting. Never text the program built: a
/// text with a hole is a [`Statement`]. Made only by the constructors below,
/// whose call sites `blackbox/tests/structure_sql.rs` counts; the senders
/// that take such text ask for this type.
pub(crate) struct Verbatim<'a>(&'a str);

impl<'a> Verbatim<'a> {
    /// `text` as a Builder or an Application wrote it.
    pub(crate) fn as_written(text: &'a str) -> Self {
        Self(text)
    }

    /// `text` as Postgres composed it itself with `format(%I)` (the statements
    /// of `TAKE_OVER_VM`): quoted by the server, not by the program.
    pub(crate) fn quoted_by_postgres(text: &'a str) -> Self {
        Self(text)
    }

    /// The text to send.
    pub(crate) fn sql(&self) -> &str {
        self.0
    }
}

impl fmt::Debug for Verbatim<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Verbatim(..)")
    }
}

mod sealed {
    pub trait Sealed {}
}

/// What may fill a hole of [`sql!`]: an [`Ident`], a [`Literal`], an integer,
/// a `&'static str` or a [`Statement`], and nothing else (the trait is
/// sealed).
pub(crate) trait Piece: sealed::Sealed + Sync {
    /// Writes the piece's SQL text.
    fn write_to(&self, out: &mut dyn fmt::Write) -> fmt::Result;
}

/// A piece as the text `format_args!` puts in its hole (no copy of it is
/// made on the way).
pub(crate) struct Shown<'a>(&'a (dyn Piece + Sync));

impl fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.write_to(f)
    }
}

/// `value` as a hole's text (the one call [`sql!`] makes for each argument).
#[doc(hidden)]
pub(crate) fn __shown<T: Piece>(value: &T) -> Shown<'_> {
    Shown(value)
}

impl sealed::Sealed for Ident {}
impl Piece for Ident {
    fn write_to(&self, out: &mut dyn fmt::Write) -> fmt::Result {
        out.write_str(&self.0)
    }
}

impl sealed::Sealed for Literal {}
impl Piece for Literal {
    fn write_to(&self, out: &mut dyn fmt::Write) -> fmt::Result {
        out.write_str(&self.0)
    }
}

impl sealed::Sealed for Statement {}
impl Piece for Statement {
    fn write_to(&self, out: &mut dyn fmt::Write) -> fmt::Result {
        out.write_str(&self.0)
    }
}

impl<T: Piece> sealed::Sealed for &T {}
impl<T: Piece> Piece for &T {
    fn write_to(&self, out: &mut dyn fmt::Write) -> fmt::Result {
        (**self).write_to(out)
    }
}

impl sealed::Sealed for &'static str {}
impl Piece for &'static str {
    fn write_to(&self, out: &mut dyn fmt::Write) -> fmt::Result {
        out.write_str(self)
    }
}

macro_rules! integer_pieces {
    ($($integer:ty),*) => {$(
        impl sealed::Sealed for $integer {}
        impl Piece for $integer {
            fn write_to(&self, out: &mut dyn fmt::Write) -> fmt::Result {
                out.write_str(&self.to_string())
            }
        }
    )*};
}
integer_pieces!(u8, u16, u32, u64, u128, usize, i16, i32, i64);

/// A [`Statement`] from a format string (a literal, or a `concat!` of
/// literals and the crate's SQL macros) and its holes, each hole an argument
/// written in the call (`sql!("DROP ROLE {role}", role = Ident::quote(name))`):
/// an [`Ident`], a [`Literal`], an integer, a `&'static str` or a
/// [`Statement`]. Another argument does not compile.
macro_rules! sql {
    ($text:expr $(, $name:ident = $piece:expr)* $(,)?) => {
        {
            // Bound by `let`, so that the `format_args!` temporaries end
            // here and are not held across an `.await` of the caller.
            let statement = $crate::platform_db::Statement::__made(format_args!(
                concat!($text)
                $(, $name = $crate::platform_db::__shown(&$piece))*
            ));
            statement
        }
    };
}
pub(crate) use sql;

#[cfg(test)]
mod tests {
    use super::*;

    /// What `quote_identifier` was before it called the crate.
    fn old_quote_identifier(name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    #[test]
    fn quote_writes_what_the_hand_written_one_did() {
        let mut names: Vec<String> = [
            "",
            "a",
            "\"",
            "\"\"",
            "a\"b\"c",
            "back\\slash",
            "\\\"",
            "nul\0inside",
            "\0",
            "'single'",
            "ünï-日本語-🦀",
            "\"é\"日\"",
            "Vm-Platform",
            "with space and ; -- /* */",
        ]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
        for byte in 0..=u8::MAX {
            names.push(char::from(byte).to_string());
            names.push(format!("a{}\"{}", char::from(byte), char::from(byte)));
        }
        names.push("x".repeat(63));
        names.push("\"".repeat(63));
        for name in &names {
            assert_eq!(
                Ident::quote(name).to_string(),
                old_quote_identifier(name),
                "{name:?}"
            );
            assert_eq!(
                postgres_protocol::escape::escape_identifier(name),
                old_quote_identifier(name),
                "the crate, {name:?}"
            );
        }
    }

    #[test]
    fn printable_is_quote_without_a_control_character() {
        for name in [
            "",
            "a",
            "a\"b",
            "back\\slash",
            "ünï-日本語-🦀",
            "Vm-Platform",
        ] {
            assert_eq!(
                Ident::printable(name).to_string(),
                Ident::quote(name).to_string()
            );
        }
        assert_eq!(Ident::printable("a\nb\"").to_string(), "U&\"a\\000Ab\"\"\"");
        assert_eq!(Ident::printable("a\\\tb").to_string(), "U&\"a\\\\\\0009b\"");
    }

    #[test]
    fn identifiers_are_quoted() {
        assert_eq!(Ident::quote("Vm-Platform").to_string(), "\"Vm-Platform\"");
        assert_eq!(Ident::quote("a\"b").to_string(), "\"a\"\"b\"");
    }

    #[test]
    fn literals_double_their_quotes() {
        assert_eq!(Statement::of(&Literal::quote("it's")).sql(), "'it''s'");
        assert_eq!(Statement::of(&Literal::quote(r"a\'b")).sql(), r"'a\''b'");
    }

    #[test]
    fn printable_literals_use_the_escape_form_only_when_they_must() {
        assert_eq!(Statement::of(&Literal::printable("it's")).sql(), "'it''s'");
        assert_eq!(
            Statement::of(&Literal::printable("a\\b")).sql(),
            "E'a\\\\b'"
        );
        assert_eq!(
            Statement::of(&Literal::printable("a\nb")).sql(),
            "E'a\\u000Ab'"
        );
    }

    #[test]
    fn a_statement_holds_its_pieces_and_does_not_print() {
        let owner = Ident::quote("o\"wner");
        let password = Literal::quote("pw'x");
        let statement = sql!(
            "ALTER ROLE {owner} PASSWORD {password} CONNECTION LIMIT {limit} {{x}} {word}",
            owner = owner,
            password = password,
            limit = 5_u32,
            word = "NOLOGIN",
        );
        assert_eq!(
            statement.sql(),
            "ALTER ROLE \"o\"\"wner\" PASSWORD 'pw''x' CONNECTION LIMIT 5 {x} NOLOGIN"
        );
        assert_eq!(format!("{statement:?}"), "Statement(..)");
        assert!(!format!("{:?}", Literal::quote("secret")).contains("secret"));
        let joined = Statement::join(", ", ["a", "b\""].map(|n| Statement::of(&Ident::quote(n))));
        assert_eq!(joined.sql(), "\"a\", \"b\"\"\"");
    }
}
