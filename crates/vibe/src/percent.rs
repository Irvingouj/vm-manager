//! Percent-encoding and strict percent-decoding of UTF-8 text.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

/// What a segment leaves as it is: letters, digits, `-`, `.`, `_` and `~`.
/// Every other byte, and every byte that is not ASCII, is written `%XX` in
/// upper case.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// What a path leaves as it is: the segment's set and `/`.
const PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'/');

/// `text` as one path segment: every byte but letters, digits, `-`, `.`, `_`
/// and `~` written `%XX`. The `percent-encoding` crate does the writing.
pub fn encode_segment(text: &str) -> String {
    utf8_percent_encode(text, SEGMENT).collect()
}

/// `text` with `/` left unencoded, for a path which may contain segments.
pub fn encode_path(text: &str) -> String {
    utf8_percent_encode(text, PATH).collect()
}

/// Why [`decode_checked`] refused a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// A `%` not followed by two hex digits.
    #[error("a % is not followed by two hex digits")]
    BrokenEscape,
    /// The bytes, once decoded, are not UTF-8.
    #[error("not UTF-8 once decoded")]
    NotUtf8,
}

/// Decodes `%XX` escapes (two hex digits, nothing else) as UTF-8. With [`Plus::Space`], a form's, `+` represents a space;
/// elsewhere it is kept as-is. Returns `None` for a broken escape or a
/// result that is not UTF-8.
///
/// Ours, and not `percent_decode_str` or `form_urlencoded::parse`
/// (percent-encoding 2.3.2 and form_urlencoded 1.2.2 were looked at): they
/// pass a `%` without two hex digits through unchanged, and read non-UTF-8
/// lossily, where the API refuses such a value.
pub fn decode_with(value: &str, plus: Plus) -> Option<String> {
    decode_checked(value, plus).ok()
}

/// What a `+` is in a text that is decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plus {
    /// A form's: a space.
    Space,
    /// Anywhere else: kept as it is.
    Kept,
}

/// [`decode_with`] with the reading as a `bool` (`true` is a form's): the
/// local run's (`tool/local/page.rs`, `tool/local/dev.rs`, not migrated yet)
/// are the callers left. Removed with them.
pub fn decode(value: &str, form: bool) -> Option<String> {
    decode_with(value, if form { Plus::Space } else { Plus::Kept })
}

/// [`decode_with`], saying why a value was refused.
pub fn decode_checked(value: &str, plus: Plus) -> Result<String, Refused> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'%' => {
                let high = bytes.get(at.saturating_add(1)).copied().and_then(digit);
                let low = bytes.get(at.saturating_add(2)).copied().and_then(digit);
                let (Some(high), Some(low)) = (high, low) else {
                    return Err(Refused::BrokenEscape);
                };
                decoded.push((high << 4) | low);
                at = at.saturating_add(3);
            }
            b'+' if plus == Plus::Space => {
                decoded.push(b' ');
                at = at.saturating_add(1);
            }
            other => {
                decoded.push(other);
                at = at.saturating_add(1);
            }
        }
    }
    String::from_utf8(decoded).map_err(|_| Refused::NotUtf8)
}

/// The value of one hex digit; nothing else counts (a sign does not).
fn digit(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

#[cfg(test)]
mod tests {
    use super::{Plus, Refused, decode_checked, decode_with, encode_path, encode_segment};

    /// What `encode_segment` and `encode_path` were before they called the
    /// crate.
    fn old_encode(text: &str, keep_slash: bool) -> String {
        let mut encoded = String::with_capacity(text.len());
        for byte in text.bytes() {
            if byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'.' | b'_' | b'~')
                || (keep_slash && byte == b'/')
            {
                encoded.push(char::from(byte));
            } else {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        }
        encoded
    }

    #[test]
    fn encoding_writes_what_the_hand_written_one_did() {
        let mut texts: Vec<String> = [
            "",
            "plain",
            "AZaz09-._~",
            "a /+é",
            "/a b/",
            "//",
            "ünï-日本語-🦀",
            "100%",
            "%41",
            "a\u{0}b",
            "a\u{7f}b",
        ]
        .iter()
        .map(|text| (*text).to_owned())
        .collect();
        // Every ASCII byte alone, between letters and in a pair; every
        // character from U+0080 up to the first plane's end in steps.
        for byte in 0..=0x7f_u8 {
            let c = char::from(byte);
            texts.push(c.to_string());
            texts.push(format!("a{c}b"));
            texts.push(format!("{c}{c}"));
        }
        for scalar in (0x80..=0x10_ffff_u32).step_by(0x3f1) {
            if let Some(c) = char::from_u32(scalar) {
                texts.push(c.to_string());
            }
        }
        for text in &texts {
            assert_eq!(encode_segment(text), old_encode(text, false), "{text:?}");
            assert_eq!(encode_path(text), old_encode(text, true), "{text:?}");
        }
    }

    #[test]
    fn decode_checked_says_why() {
        assert_eq!(
            decode_checked("a%2", Plus::Kept),
            Err(Refused::BrokenEscape)
        );
        assert_eq!(
            decode_checked("%+1", Plus::Space),
            Err(Refused::BrokenEscape)
        );
        assert_eq!(decode_checked("%FF", Plus::Kept), Err(Refused::NotUtf8));
        assert_eq!(decode_checked("a%20b", Plus::Kept).as_deref(), Ok("a b"));
    }

    #[test]
    fn encode_segment_keeps_only_unreserved_bytes() {
        assert_eq!(encode_segment("AZaz09-._~"), "AZaz09-._~");
        assert_eq!(encode_segment("a /+é"), "a%20%2F%2B%C3%A9");
    }

    #[test]
    fn encode_path_also_keeps_slashes() {
        assert_eq!(encode_path("/a b/"), "/a%20b/");
    }

    #[test]
    fn decode_keeps_plus_unless_reading_a_form() {
        assert_eq!(decode_with("a+b%20c", Plus::Kept).as_deref(), Some("a+b c"));
        assert_eq!(
            decode_with("a+b%20c", Plus::Space).as_deref(),
            Some("a b c")
        );
    }

    #[test]
    fn decode_refuses_broken_escapes_and_non_utf8() {
        assert_eq!(decode_with("%", Plus::Kept), None);
        // Two hex digits and nothing else: a number's sign is not one.
        assert_eq!(decode_with("%+1", Plus::Kept), None);
        assert_eq!(decode_with("%+f", Plus::Space), None);
        assert_eq!(decode_with("%-1", Plus::Kept), None);
        assert_eq!(decode_with("%GG", Plus::Kept), None);
        assert_eq!(decode_with("%FF", Plus::Kept), None);
    }
}
