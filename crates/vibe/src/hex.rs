//! Bytes as lower-case hex: digests, fingerprints, random names and
//! credentials. The one encoder of the program and of the tool.

use data_encoding::HEXLOWER;

/// `bytes` in lower-case hex: `data-encoding`'s `HEXLOWER`.
pub fn encode(bytes: &[u8]) -> String {
    HEXLOWER.encode(bytes)
}

/// `bytes` in lower-case hex, put at the end of `text`.
pub fn push(text: &mut String, bytes: &[u8]) {
    HEXLOWER.encode_append(bytes, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `encode` and `push` were before they called the crate.
    fn old_encode(bytes: &[u8]) -> String {
        let mut text = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            text.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
            text.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
        }
        text
    }

    #[test]
    fn hex_is_what_the_hand_written_one_wrote() {
        let every: Vec<u8> = (0..=u8::MAX).collect();
        let mut inputs: Vec<Vec<u8>> = vec![
            Vec::new(),
            "héllo 日本語".as_bytes().to_vec(),
            vec![0; 32],
            vec![0xff; 33],
            every.iter().rev().copied().collect(),
            every.clone(),
        ];
        inputs.extend(every.iter().map(|byte| vec![*byte]));
        inputs.extend(every.iter().map(|byte| vec![*byte, 0x0f, *byte]));
        for input in &inputs {
            assert_eq!(encode(input), old_encode(input), "{input:?}");
            let mut text = String::from("é:");
            push(&mut text, input);
            assert_eq!(text, format!("é:{}", old_encode(input)), "{input:?}");
        }
    }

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
