//! A closed set of words as a column stores it. The macro that makes a set,
//! `words!`, and the one that reads a name with rules from a column,
//! `sql_name!`, are `vibe_protocol`'s (`#[macro_use] extern crate` in
//! `lib.rs`), so that the protocol's own sets are made the same way;
//! `sql_words!` here adds the column's `FromSql` and `ToSql` for a set that
//! is stored (docs/adr/0031, docs/adr/0036). A set that lives in a
//! crate that cannot use the macro (`authz`) gives the same four members by
//! hand and is stored through [`Stored`].

use tokio_postgres::types::{FromSql, IsNull, ToSql, Type, to_sql_checked};

/// A column held a word the set does not have: a newer program's, or a
/// damaged row. It fails the read; it is never taken for a member.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct UnknownWord(pub &'static str);

/// A closed set of words: what `words!` writes, and what a set written by
/// hand elsewhere (`authz::AccessLevel`, `authz::Actor`) gives too.
pub trait Words: Copy + 'static {
    /// What a word outside the set is, for the error of a column read.
    const WHAT: &'static str;

    /// The word on the wire.
    fn word(self) -> &'static str;

    /// The member a word names, exactly as written.
    fn of(word: &str) -> Option<Self>;
}

impl Words for authz::AccessLevel {
    const WHAT: &'static str = "a Grant of an unknown Access level";

    fn word(self) -> &'static str {
        Self::word(self)
    }

    fn of(word: &str) -> Option<Self> {
        Self::of(word)
    }
}

impl Words for authz::Actor {
    const WHAT: &'static str = "an actor the program does not know";

    fn word(self) -> &'static str {
        Self::word(self)
    }

    fn of(word: &str) -> Option<Self> {
        Self::of(word)
    }
}

/// A word of a set as a column stores it: read through the set's one reader,
/// written as its word. A word the set does not have fails the read; it is
/// never taken for a member. (The orphan rule keeps `FromSql` off a type of
/// another crate; the sets of this crate implement it themselves.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stored<T>(pub T);

impl<'a, T: Words> FromSql<'a> for Stored<T> {
    fn from_sql(
        ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let word = <&str as FromSql>::from_sql(ty, raw)?;
        T::of(word)
            .map(Self)
            .ok_or_else(|| UnknownWord(T::WHAT).into())
    }

    fn accepts(ty: &Type) -> bool {
        <&str as FromSql>::accepts(ty)
    }
}

impl<T: Words + std::fmt::Debug> ToSql for Stored<T> {
    fn to_sql(
        &self,
        ty: &Type,
        out: &mut bytes::BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        self.0.word().to_sql(ty, out)
    }

    fn accepts(ty: &Type) -> bool {
        <&str as ToSql>::accepts(ty)
    }

    to_sql_checked!();
}

/// A closed list of cases that is never read or written as data: only `ALL`,
/// in declaration order, and the visibility the caller gives. No word, no
/// `of`, no serde (a set that is stored, sent or read back is `words!`).
macro_rules! listed {
    ($(#[$meta:meta])* $vis:vis $name:ident { $($(#[$vmeta:meta])* $variant:ident),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $vis enum $name { $($(#[$vmeta])* $variant),* }

        impl $name {
            /// Every case, in the order they are written here.
            #[cfg_attr(not(test), allow(dead_code, reason = "an `allow`, not an `expect` (rule 10): inside a macro that every list expands, where an `expect` would be unfulfilled for the lists whose `ALL` is used only by tests"))]
            $vis const ALL: &'static [Self] = &[$(Self::$variant),*];
        }
    };
}

/// `FromSql` and `ToSql` for a set made by `words!`: a column of text read
/// through the set's `of`, written as its `word`. `$what` says what a word
/// outside the set is.
macro_rules! sql_words {
    ($name:ident, $what:literal) => {
        impl $crate::words::Words for $name {
            const WHAT: &'static str = $what;

            fn word(self) -> &'static str {
                Self::word(self)
            }

            fn of(word: &str) -> Option<Self> {
                Self::of(word)
            }
        }

        impl<'a> tokio_postgres::types::FromSql<'a> for $name {
            fn from_sql(
                ty: &tokio_postgres::types::Type,
                raw: &'a [u8],
            ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
                Ok(
                    <$crate::words::Stored<Self> as tokio_postgres::types::FromSql>::from_sql(
                        ty, raw,
                    )?
                    .0,
                )
            }

            fn accepts(ty: &tokio_postgres::types::Type) -> bool {
                <&str as tokio_postgres::types::FromSql>::accepts(ty)
            }
        }

        impl tokio_postgres::types::ToSql for $name {
            fn to_sql(
                &self,
                ty: &tokio_postgres::types::Type,
                out: &mut bytes::BytesMut,
            ) -> Result<tokio_postgres::types::IsNull, Box<dyn std::error::Error + Sync + Send>>
            {
                self.word().to_sql(ty, out)
            }

            fn accepts(ty: &tokio_postgres::types::Type) -> bool {
                <&str as tokio_postgres::types::ToSql>::accepts(ty)
            }

            tokio_postgres::types::to_sql_checked!();
        }
    };
}
