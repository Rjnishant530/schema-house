//! The developer's free-text extra instructions (R19, KTD6) and the per-prompt fence nonce.
//!
//! [`ExtraInstructions`] is the only way to put developer text into a prompt. Its
//! constructor validates and normalises the text once; the prompt builders in
//! [`crate::prompts`] then fence it in a nonce-tagged block. The type deliberately has no
//! `Serialize`/`Deserialize`: the text is never written to prefs or to the arrangement
//! DATA JSON (R19: not saved between sessions).

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Developer style guidance for one AI call: trimmed, at most
/// [`ExtraInstructions::MAX_CHARS`] Unicode scalar values, LF newlines only, at most two
/// consecutive blank lines, and no control (`Cc`, except `\n` and `\t`) or format (`Cf`)
/// characters — which covers bidi overrides, zero-width characters and the tag block
/// U+E0000–U+E007F. Never empty.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExtraInstructions(String);

/// Why the developer's text cannot be sent. `Display` is a one-line message for the panel
/// and never echoes the text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InstructionsError {
    /// Longer than the cap after normalising. The text is never truncated.
    #[error(
        "Extra instructions are {actual} characters long; the limit is {limit}. Shorten them and try again."
    )]
    TooLong { limit: usize, actual: usize },
    /// The text contains a NUL character.
    #[error("Extra instructions contain a NUL character, which cannot be sent.")]
    ContainsNul,
}

impl ExtraInstructions {
    /// The cap, in Unicode scalar values (Rust `char`s), counted after normalising.
    pub const MAX_CHARS: usize = 1_000;

    /// Validate and normalise `raw`:
    /// 1. reject NUL;
    /// 2. CRLF, CR, U+2028 and U+2029 become LF;
    /// 3. strip `Cc` (except `\n`, `\t`), `Cf` and U+E0000–U+E007F;
    /// 4. blank (whitespace-only) lines become empty, and runs of more than two are cut to two;
    /// 5. trim;
    /// 6. empty → `Ok(None)`; longer than [`Self::MAX_CHARS`] → [`InstructionsError::TooLong`].
    pub fn new(raw: &str) -> Result<Option<Self>, InstructionsError> {
        if raw.contains('\0') {
            return Err(InstructionsError::ContainsNul);
        }
        let mut cleaned = String::with_capacity(raw.len());
        let mut chars = raw.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    cleaned.push('\n');
                }
                '\u{2028}' | '\u{2029}' => cleaned.push('\n'),
                c if is_stripped(c) => {}
                c => cleaned.push(c),
            }
        }

        let mut out = String::with_capacity(cleaned.len());
        let mut blank_run = 0usize;
        for (i, line) in cleaned.split('\n').enumerate() {
            let blank = line.trim().is_empty();
            if blank {
                blank_run += 1;
                if blank_run > 2 {
                    continue;
                }
            } else {
                blank_run = 0;
            }
            if i > 0 {
                out.push('\n');
            }
            if !blank {
                out.push_str(line);
            }
        }
        let text = out.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let actual = text.chars().count();
        if actual > Self::MAX_CHARS {
            return Err(InstructionsError::TooLong {
                limit: Self::MAX_CHARS,
                actual,
            });
        }
        Ok(Some(ExtraInstructions(text.to_owned())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ExtraInstructions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `Cc` other than newline and tab, `Cf`, and the whole tag block.
fn is_stripped(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || ('\u{E0000}'..='\u{E007F}').contains(&c)
        || is_format(c)
}

/// Unicode General_Category = Format (`Cf`), Unicode 16.0. `std` has no category lookup and
/// the set is small and stable, so it is listed here rather than adding a dependency.
/// Source: https://www.unicode.org/Public/16.0.0/ucd/extracted/DerivedGeneralCategory.txt
const FORMAT_RANGES: &[(u32, u32)] = &[
    (0x00AD, 0x00AD),
    (0x0600, 0x0605),
    (0x061C, 0x061C),
    (0x06DD, 0x06DD),
    (0x070F, 0x070F),
    (0x0890, 0x0891),
    (0x08E2, 0x08E2),
    (0x180E, 0x180E),
    (0x200B, 0x200F),
    (0x202A, 0x202E),
    (0x2060, 0x2064),
    (0x2066, 0x206F),
    (0xFEFF, 0xFEFF),
    (0xFFF9, 0xFFFB),
    (0x110BD, 0x110BD),
    (0x110CD, 0x110CD),
    (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0001, 0xE0001),
    (0xE0020, 0xE007F),
];

fn is_format(c: char) -> bool {
    let c = c as u32;
    FORMAT_RANGES.iter().any(|&(lo, hi)| (lo..=hi).contains(&c))
}

// ---------------------------------------------------------------------------------------
// Fence nonce
// ---------------------------------------------------------------------------------------

/// A random 128-bit value, as 32 lowercase hex digits, used in the prompt's block tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FenceNonce(String);

/// Fresh draws before giving up; a collision with 128 random bits only happens if the
/// text already contains a nonce it could not have known, so one draw is the norm.
const MAX_DRAWS: usize = 8;

impl FenceNonce {
    /// A fresh nonce that appears (case-insensitively) in none of `texts`. After
    /// [`MAX_DRAWS`] colliding draws the last draw is returned; the send-time check
    /// ([`FenceNonce::fences`]) then refuses the prompt.
    pub(crate) fn avoiding(texts: &[&str]) -> Self {
        Self::avoiding_with(texts, random_u128)
    }

    pub(crate) fn avoiding_with(texts: &[&str], mut draw: impl FnMut() -> u128) -> Self {
        let mut nonce = FenceNonce(format!("{:032x}", draw()));
        for _ in 1..MAX_DRAWS {
            if nonce.fences(texts) {
                break;
            }
            nonce = FenceNonce(format!("{:032x}", draw()));
        }
        nonce
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// True if no text contains the nonce (ASCII case-insensitive), so the block tags
    /// cannot be forged from inside a block.
    pub(crate) fn fences(&self, texts: &[&str]) -> bool {
        let n = self.0.as_bytes();
        texts.iter().all(|t| {
            !t.as_bytes()
                .windows(n.len())
                .any(|w| w.eq_ignore_ascii_case(n))
        })
    }
}

/// 128 unpredictable bits from `std`: each `RandomState::new()` carries SipHash keys seeded
/// from the OS RNG (per thread) and then advanced, so two keyed hashes of a process-wide
/// counter and the clock give two independent 64-bit halves.
fn random_u128() -> u128 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let half = |lane: u64| {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(lane);
        h.write_u64(count);
        h.write_u128(nanos);
        h.finish()
    };
    (u128::from(half(0)) << 64) | u128::from(half(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colliding_draw_is_replaced() {
        let first = format!("{:032x}", 1u128);
        let text = format!("data mentions {} in upper case", first.to_uppercase());
        let mut draws = [1u128, 2].into_iter();
        let n = FenceNonce::avoiding_with(&[&text], || draws.next().unwrap());
        assert_eq!(n.as_str(), format!("{:032x}", 2u128));
        assert!(n.fences(&[&text]));
    }

    #[test]
    fn gives_up_after_max_draws_and_the_check_still_refuses() {
        let text = format!("{:032x}", 7u128);
        let mut calls = 0;
        let n = FenceNonce::avoiding_with(&[&text], || {
            calls += 1;
            7
        });
        assert_eq!(calls, MAX_DRAWS);
        assert!(!n.fences(&[&text]));
    }

    #[test]
    fn random_nonces_differ() {
        let a = random_u128();
        let b = random_u128();
        assert_ne!(a, b);
        assert_ne!(a >> 64, a & u128::from(u64::MAX), "halves are independent");
    }

    #[test]
    fn every_listed_format_char_is_stripped() {
        for &(lo, hi) in FORMAT_RANGES {
            for cp in lo..=hi {
                if let Some(c) = char::from_u32(cp) {
                    assert!(is_stripped(c), "U+{cp:04X}");
                }
            }
        }
        assert!(!is_stripped('\n') && !is_stripped('\t') && !is_stripped('a'));
    }
}
