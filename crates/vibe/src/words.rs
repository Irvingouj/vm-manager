//! An enum of words, written once: the one macro for a closed set of words
//! that is also read from and written to a column, a file or the wire
//! (docs/adr/0031). The macro is textual (`#[macro_use]` in `lib.rs`), so a
//! module that has a set of words uses it without depending on another.

/// An enum of words: `ALL` in declaration order, and `word` for each.
macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $word:literal),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub enum $name { $(#[serde(rename = $word)] $variant),* }

        impl $name {
            /// Every word, in the order they are written here (the SDK's
            /// vocabulary is rendered from these lists).
            #[cfg(test)]
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            /// The word on the wire.
            #[must_use]
            #[cfg_attr(not(test), allow(dead_code, reason = "some sets are written only through serde and read back by the SDK's list in tests"))]
            pub const fn word(self) -> &'static str {
                match self { $(Self::$variant => $word),* }
            }
        }
    };
}
