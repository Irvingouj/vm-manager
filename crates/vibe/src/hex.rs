//! Bytes as lower-case hex: digests, fingerprints, random names and
//! credentials. The one encoder of the program and of the tool.

/// `bytes` in lower-case hex.
pub fn encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    push(&mut text, bytes);
    text
}

/// `bytes` in lower-case hex, put at the end of `text`.
pub fn push(text: &mut String, bytes: &[u8]) {
    for byte in bytes {
        text.push(digit(byte >> 4));
        text.push(digit(byte & 0x0f));
    }
}

fn digit(nibble: u8) -> char {
    char::from_digit(u32::from(nibble), 16).unwrap_or('0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_lower_case_and_two_digits_a_byte() {
        assert_eq!(encode(&[0x00, 0xab, 0xff, 0x09]), "00abff09");
        assert_eq!(encode(&[]), "");
    }

    #[test]
    fn push_keeps_what_was_there() {
        let mut text = String::from("sha256:");
        push(&mut text, &[0x1f]);
        assert_eq!(text, "sha256:1f");
    }
}
