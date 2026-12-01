//! An enum of words, written once: the one macro for a closed set of words
//! that is also read from and written to a column, a file or the wire
//! (docs/adr/0031, docs/adr/0036). The macros are exported, and textual
//! inside this crate (`#[macro_use]` in `lib.rs`): the program takes them
//! with `#[macro_use] extern crate vibe_protocol`, so a module that has a set
//! of words uses it without depending on another.
//!
//! One literal a variant gives the enum, `ALL`, `word`, `of` (the one reader
//! of the words) and the serde rename; the program's `sql_words!` adds the
//! column's `FromSql` and `ToSql` for a set that is stored, and `sql_name!`
//! here reads a name with rules from a column (expanded where
//! `tokio_postgres` is: the program, and this crate with the feature `sql`).

/// An enum of words: `ALL` in declaration order, `word` and `of` for each.
#[macro_export]
macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $word:literal),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub enum $name { $($(#[$vmeta])* #[serde(rename = $word)] $variant),* }

        impl $name {
            /// Every word, in the order they are written here (the SDK's
            /// vocabulary is rendered from these lists).
            #[cfg_attr(not(test), allow(dead_code, reason = "an `allow`, not an `expect` (rule 10): this is inside a macro that every set expands, and an `expect` would be unfulfilled in the expansions where the item is used; some sets are listed only by tests"))]
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            /// The word on the wire.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code, reason = "an `allow`, not an `expect` (rule 10): inside the macro every set expands, where an `expect` would be unfulfilled for the sets that call it; some sets are written only through serde"))]
            pub const fn word(self) -> &'static str {
                match self { $(Self::$variant => $word),* }
            }

            /// The member a word names, exactly as written: the one reader
            /// of the words.
            #[must_use]
            #[allow(
                dead_code,
                reason = "an `allow`, not an `expect` (rule 10): inside the macro every set expands, where an `expect` would be unfulfilled for the sets that call it; some sets are read only through serde"
            )]
            pub fn of(word: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|member| member.word() == word)
            }
        }
    };
}

/// `FromSql` for a name with rules (`ApplicationName`, `ResourceName`,
/// `Group`): a column of text read through the type's constructor `$make`.
/// A stored value that fails the rule fails the read of its row, as a stored
/// word outside a set does ([`UnknownWord`]); no write path of the program
/// stores one.
#[macro_export]
macro_rules! sql_name {
    ($name:ty, $make:path) => {
        impl<'a> tokio_postgres::types::FromSql<'a> for $name {
            fn from_sql(
                ty: &tokio_postgres::types::Type,
                raw: &'a [u8],
            ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
                let text = <&str as tokio_postgres::types::FromSql>::from_sql(ty, raw)?;
                Ok($make(text)?)
            }

            fn accepts(ty: &tokio_postgres::types::Type) -> bool {
                <&str as tokio_postgres::types::FromSql>::accepts(ty)
            }
        }
    };
}
