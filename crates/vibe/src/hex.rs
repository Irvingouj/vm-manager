//! Bytes as lower-case hex: digests, fingerprints, random names and
//! credentials. The one encoder of the program and of the tool.

use data_encoding::{HEXLOWER, HEXLOWER_PERMISSIVE};
use sha2::{Digest, Sha256};

/// `bytes` in lower-case hex: `data-encoding`'s `HEXLOWER`.
pub fn encode(bytes: &[u8]) -> String {
    HEXLOWER.encode(bytes)
}

/// The bytes `text` spells in hex, upper or lower case; `None` for an odd
/// number of digits or a character that is not a hex digit.
pub fn decode(text: &str) -> Option<Vec<u8>> {
    HEXLOWER_PERMISSIVE.decode(text.as_bytes()).ok()
}

/// The SHA-256 of `bytes`, in lower-case hex.
pub fn sha256(bytes: &[u8]) -> String {
    encode(&Sha256::digest(bytes))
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
    fn hex_is_read_back_in_either_case_and_nothing_else_is() {
        assert_eq!(decode("00ff"), Some(vec![0, 255]));
        assert_eq!(decode("00FF"), Some(vec![0, 255]));
        assert_eq!(decode(""), Some(Vec::new()));
        assert_eq!(decode("f"), None);
        assert_eq!(decode("+f"), None);
        assert_eq!(decode("zz"), None);
        assert_eq!(decode(&encode(b"abc")), Some(b"abc".to_vec()));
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
    fn sha256_is_the_digest_in_lower_case_hex() {
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn push_keeps_what_was_there() {
        let mut text = String::from("sha256:");
        push(&mut text, &[0x1f]);
        assert_eq!(text, "sha256:1f");
    }
}
