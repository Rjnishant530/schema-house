//! Line-ending normalization and migration fingerprints (KTD6).
//!
//! Every crate that compares migration content or file bytes goes through
//! these helpers, so git's `autocrlf` or an editor's BOM never looks like a
//! change. Normalization is for comparison only; applied SQL is never altered.

use std::borrow::Cow;

use sha2::{Digest, Sha256};

const BOM: &str = "\u{feff}";

/// Strips one leading UTF-8 BOM, if present.
pub fn strip_bom(text: &str) -> &str {
    text.strip_prefix(BOM).unwrap_or(text)
}

/// Byte-level form of [`strip_bom`]: strips one leading UTF-8 BOM (`EF BB BF`).
pub fn strip_bom_bytes(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(BOM.as_bytes()).unwrap_or(bytes)
}

/// Strips one leading UTF-8 BOM and converts CRLF and lone CR to LF.
pub fn normalize_for_fingerprint(text: &str) -> String {
    let text = strip_bom(text);
    normalize_newlines(text).into_owned()
}

/// Lowercase hex SHA-256 of [`normalize_for_fingerprint`]`(text)`.
pub fn fingerprint(text: &str) -> String {
    let digest = Sha256::digest(normalize_for_fingerprint(text).as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest.iter() {
        out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(byte & 0xf), 16).unwrap_or('0'));
    }
    out
}

/// Converts CRLF and lone CR to LF; borrows when there is nothing to change.
pub fn normalize_newlines(text: &str) -> Cow<'_, str> {
    if !text.contains('\r') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Byte-level form of [`normalize_for_fingerprint`], used by the atomic
/// writer's "skip when unchanged" comparison: strips a leading UTF-8 BOM and
/// converts CRLF and lone CR to LF.
pub fn normalize_bytes(bytes: &[u8]) -> Cow<'_, [u8]> {
    let bytes = strip_bom_bytes(bytes);
    if !bytes.contains(&b'\r') {
        return Cow::Borrowed(bytes);
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push(b'\n');
            if bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crlf_cr_and_bom_fingerprint_the_same() {
        let lf = "create table a();\nselect 1;\n";
        let crlf = "\u{feff}create table a();\r\nselect 1;\r\n";
        let cr = "create table a();\rselect 1;\r";
        assert_eq!(fingerprint(lf), fingerprint(crlf));
        assert_eq!(fingerprint(lf), fingerprint(cr));
        assert_ne!(fingerprint(lf), fingerprint("create table b();\n"));
        assert_eq!(fingerprint(lf).len(), 64);
    }

    #[test]
    fn known_sha256() {
        assert_eq!(
            fingerprint("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn bytes_match_str() {
        let s = "\u{feff}a\r\nb\rc\n";
        assert_eq!(
            normalize_bytes(s.as_bytes()).as_ref(),
            normalize_for_fingerprint(s).as_bytes()
        );
    }
}
