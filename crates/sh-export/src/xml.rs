//! XML text safety and deterministic number formatting for the SVG writer.
//!
//! The `svg` crate escapes text nodes with `&`, `<`, `>` only and attribute values
//! the same way (no quotes). So user text (names, types, comments, notes) never goes
//! into attributes; it is written through [`XmlText`], which escapes all five XML
//! specials and drops characters XML 1.0 forbids.

use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::Hash;

/// Whether `c` may appear in an XML 1.0 document.
fn is_xml_char(c: char) -> bool {
    matches!(c,
        '\u{9}' | '\u{A}' | '\u{D}'
        | '\u{20}'..='\u{D7FF}'
        | '\u{E000}'..='\u{FFFD}'
        | '\u{10000}'..='\u{10FFFF}')
}

/// One line of display text: XML-forbidden characters (C0 controls, U+FFFE/U+FFFF)
/// are removed and tab / CR / LF become spaces.
pub fn sanitize_line(s: &str) -> String {
    s.chars()
        .filter(|&c| is_xml_char(c))
        .map(|c| {
            if matches!(c, '\t' | '\r' | '\n') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Escapes `& < > " '` and removes XML-forbidden characters (tab/CR/LF are kept).
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().filter(|&c| is_xml_char(c)) {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// A text node holding already-escaped content (built only via [`XmlText::new`],
/// which escapes), written inline without surrounding newlines.
#[derive(Clone, Debug)]
pub struct XmlText(String);

impl XmlText {
    /// Sanitizes `text` as a single line and escapes it.
    pub fn new(text: &str) -> Self {
        XmlText(escape(&sanitize_line(text)))
    }
}

impl fmt::Display for XmlText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl svg::Node for XmlText {
    fn get_name(&self) -> &str {
        "text"
    }

    fn is_bare(&self) -> bool {
        true
    }
}

impl svg::node::NodeDefaultHash for XmlText {
    fn default_hash(&self, state: &mut DefaultHasher) {
        self.0.hash(state);
    }
}

/// Fixed-precision number: at most two decimals, trailing zeros trimmed, no `-0`,
/// non-finite values become `0`.
pub fn num(v: f32) -> String {
    if !v.is_finite() {
        return "0".to_owned();
    }
    let mut s = format!("{:.2}", f64::from(v));
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" {
        s = "0".to_owned();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_all_specials_and_strips_controls() {
        assert_eq!(
            escape("a&b<c>d\"e'f\u{0}g\u{1b}h\u{FFFE}"),
            "a&amp;b&lt;c&gt;d&quot;e&apos;fgh"
        );
        assert_eq!(sanitize_line("a\tb\nc\r"), "a b c ");
    }

    #[test]
    fn formats_numbers_deterministically() {
        assert_eq!(num(1.0), "1");
        assert_eq!(num(1.5), "1.5");
        assert_eq!(num(1.256), "1.26");
        assert_eq!(num(-0.001), "0");
        assert_eq!(num(f32::NAN), "0");
        assert_eq!(num(120.0), "120");
    }
}
