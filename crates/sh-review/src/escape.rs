//! The KTD12 escaper: values from the schema, git or the filesystem are
//! written so they cannot change how the text around them reads. Shared by
//! the Markdown, the image legend, and the app's review header and picker.
//!
//! - Every C0 and C1 control, line or paragraph separator and Unicode
//!   format character (Cf: bidi controls, zero-width characters, the soft
//!   hyphen, tag characters, ...) is written as visible `\u{XXXX}` text,
//!   because a code span does not isolate bidirectional text.
//! - A literal `\u` is written `\u{5C}u`, so every `\u{` in the output is an
//!   escape.
//! - An empty value is the fixed word `(empty)`.

use std::borrow::Cow;
use std::fmt::Write as _;

use unicode_general_category::{GeneralCategory, get_general_category};

/// What an empty value is shown as.
pub const EMPTY_VALUE: &str = "(empty)";

fn needs_escape(c: char) -> bool {
    matches!(
        get_general_category(c),
        GeneralCategory::Control
            | GeneralCategory::Format
            | GeneralCategory::LineSeparator
            | GeneralCategory::ParagraphSeparator
    )
}

/// `value` with invisible and reordering characters made visible, for any
/// plain-text surface. Empty stays empty; see [`display_value`].
pub fn escape_value(value: &str) -> Cow<'_, str> {
    let clean = !value.contains("\\u") && !value.chars().any(needs_escape);
    if clean {
        return Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(value.len() + 8);
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if needs_escape(c) || (c == '\\' && chars.peek() == Some(&'u')) {
            let _ = write!(out, "\\u{{{:X}}}", c as u32);
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// `text` with every character [`escape_value`] escapes made visible
/// except `\n`, which stays a line break; a literal `\u` is kept. For a
/// line-oriented log whose own lines must stay, as a backstop behind
/// [`escape_value`] on each value.
pub fn escape_controls(text: &str) -> Cow<'_, str> {
    if !text.chars().any(|c| c != '\n' && needs_escape(c)) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if c != '\n' && needs_escape(c) {
            let _ = write!(out, "\\u{{{:X}}}", c as u32);
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// [`escape_value`], with an empty value shown as [`EMPTY_VALUE`]: for the
/// app's header and picker and the image legend.
pub fn display_value(value: &str) -> Cow<'_, str> {
    if value.is_empty() {
        Cow::Borrowed(EMPTY_VALUE)
    } else {
        escape_value(value)
    }
}

/// `value` as one Markdown code span that renders literally: escaped, and
/// fenced with one backtick more than its longest backtick run. Padded
/// with a space on each side when the text starts or ends with a backtick,
/// or starts and ends with a space (CommonMark strips one of each). Code
/// spans are never autolinked, mention-linked or parsed as HTML. An empty
/// value is [`EMPTY_VALUE`], outside a span.
pub fn code_span(value: &str) -> String {
    if value.is_empty() {
        return EMPTY_VALUE.to_owned();
    }
    let text = escape_value(value);
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    let all_spaces = text.chars().all(|c| c == ' ');
    let pad = text.starts_with('`')
        || text.ends_with('`')
        || (text.starts_with(' ') && text.ends_with(' ') && !all_spaces);
    let pad = if pad { " " } else { "" };
    format!("{fence}{pad}{text}{pad}{fence}")
}
