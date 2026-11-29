//! Percent-encoding and strict percent-decoding of UTF-8 text.

/// `text` as one path segment: every byte but letters, digits, `-`, `.`, `_`
/// and `~` written `%XX`.
pub fn encode_segment(text: &str) -> String {
    encode(text, false)
}

/// `text` with `/` left unencoded, for a path which may contain segments.
pub fn encode_path(text: &str) -> String {
    encode(text, true)
}

/// Decodes `%XX` escapes (two hex digits, nothing else) as UTF-8. In a form, `+` represents a space;
/// elsewhere it is kept as-is. Returns `None` for a broken escape or a
/// result that is not UTF-8.
pub fn decode(value: &str, form: bool) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'%' => {
                let high = bytes.get(at.saturating_add(1)).copied().and_then(digit)?;
                let low = bytes.get(at.saturating_add(2)).copied().and_then(digit)?;
                decoded.push((high << 4) | low);
                at = at.saturating_add(3);
            }
            b'+' if form => {
                decoded.push(b' ');
                at = at.saturating_add(1);
            }
            other => {
                decoded.push(other);
                at = at.saturating_add(1);
            }
        }
    }
    String::from_utf8(decoded).ok()
}

/// The value of one hex digit; nothing else counts (a sign does not).
fn digit(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

fn encode(text: &str, keep_slash: bool) -> String {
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

#[cfg(test)]
mod tests {
    use super::{decode, encode_path, encode_segment};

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
        assert_eq!(decode("a+b%20c", false).as_deref(), Some("a+b c"));
        assert_eq!(decode("a+b%20c", true).as_deref(), Some("a b c"));
    }

    #[test]
    fn decode_refuses_broken_escapes_and_non_utf8() {
        assert_eq!(decode("%", false), None);
        // Two hex digits and nothing else: a number's sign is not one.
        assert_eq!(decode("%+1", false), None);
        assert_eq!(decode("%+f", true), None);
        assert_eq!(decode("%-1", false), None);
        assert_eq!(decode("%GG", false), None);
        assert_eq!(decode("%FF", false), None);
    }
}
