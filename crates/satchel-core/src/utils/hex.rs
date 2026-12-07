//! Lowercase hex for digests that are stored or compared as text.

use std::fmt::Write as _;

/// Two lowercase hex digits per byte, no separator: the text `{:x}` produced
/// for sha2 0.10 digests. Persisted identifiers depend on this exact form.
pub fn lower_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The value of one ASCII hex digit, either case.
pub fn hex_digit(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{hex_digit, lower_hex};
    use sha2::{Digest, Sha256};

    #[test]
    fn sha256_of_abc_matches_the_fips_vector() {
        assert_eq!(
            lower_hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(lower_hex(&[0x00, 0x0f, 0xa0, 0xff]), "000fa0ff");
    }

    #[test]
    fn hex_digit_reads_both_cases_and_rejects_the_rest() {
        assert_eq!(hex_digit(b'0'), Some(0));
        assert_eq!(hex_digit(b'a'), Some(10));
        assert_eq!(hex_digit(b'F'), Some(15));
        assert_eq!(hex_digit(b'g'), None);
        assert_eq!(hex_digit(0xc3), None);
    }
}
