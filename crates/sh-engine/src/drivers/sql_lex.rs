//! A small, forgiving SQL tokenizer shared by the drivers.
//!
//! It is not a parser: it only knows enough lexical structure (comments,
//! string literals, quoted identifiers, PostgreSQL dollar quotes, nesting) to
//! find keywords and balanced parentheses in untrusted SQL without being
//! fooled by text inside literals or comments. It never fails: unterminated
//! constructs run to the end of the input.

/// Lexical rules that differ between dialects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Flavor {
    /// `$tag$ ... $tag$` bodies (PostgreSQL).
    pub dollar_quotes: bool,
    /// Backslash escapes inside `'...'` (MySQL by default; PostgreSQL `E'...'`).
    pub backslash_escapes: bool,
    /// `` `ident` `` and `[ident]` quoted identifiers (MySQL, SQLite).
    pub backtick_and_brackets: bool,
}

impl Flavor {
    pub const POSTGRES: Flavor = Flavor {
        dollar_quotes: true,
        backslash_escapes: false,
        backtick_and_brackets: false,
    };
    pub const SQLITE: Flavor = Flavor {
        dollar_quotes: false,
        backslash_escapes: false,
        backtick_and_brackets: true,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Keyword, unquoted identifier or number.
    Word,
    /// Quoted identifier; the payload is the unescaped name.
    Quoted(String),
    /// String literal (raw text includes the quotes).
    Str,
    /// Dollar-quoted body (raw text includes the delimiters).
    Dollar,
    /// Any other single character (`(`, `)`, `,`, `;`, `.`, operators...).
    Punct(char),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

impl Token {
    pub fn text<'a>(&self, sql: &'a str) -> &'a str {
        &sql[self.start..self.end]
    }

    /// Case-insensitive keyword match (unquoted words only).
    pub fn is_kw(&self, sql: &str, kw: &str) -> bool {
        self.kind == Kind::Word && self.text(sql).eq_ignore_ascii_case(kw)
    }

    pub fn is_punct(&self, c: char) -> bool {
        self.kind == Kind::Punct(c)
    }

    /// The identifier this token names: unquoted words as written, quoted
    /// identifiers unescaped. `None` for anything else.
    pub fn ident(&self, sql: &str) -> Option<String> {
        match &self.kind {
            Kind::Word => Some(self.text(sql).to_string()),
            Kind::Quoted(name) => Some(name.clone()),
            _ => None,
        }
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$' || !c.is_ascii()
}

/// Tokenize `sql`, dropping whitespace and comments.
pub(crate) fn tokenize(sql: &str, flavor: Flavor) -> Vec<Token> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < sql.len() {
        let c = sql[i..].chars().next().expect("in bounds");
        let start = i;
        // Whitespace.
        if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        }
        // Line comment.
        if sql[i..].starts_with("--") {
            i = sql[i..].find('\n').map_or(sql.len(), |p| i + p + 1);
            continue;
        }
        // Block comment (nesting, as PostgreSQL does; harmless elsewhere).
        if sql[i..].starts_with("/*") {
            let mut depth = 0usize;
            while i < sql.len() {
                if sql[i..].starts_with("/*") {
                    depth += 1;
                    i += 2;
                } else if sql[i..].starts_with("*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += sql[i..].chars().next().map_or(1, char::len_utf8);
                }
            }
            continue;
        }
        // String literal, optionally with an E prefix (PostgreSQL escapes).
        let e_prefix = (c == 'E' || c == 'e')
            && bytes.get(i + 1) == Some(&b'\'')
            && (i == 0 || !sql[..i].chars().next_back().is_some_and(is_word_char));
        if c == '\'' || e_prefix {
            let escapes = flavor.backslash_escapes || e_prefix;
            i += if e_prefix { 2 } else { 1 };
            while i < sql.len() {
                match bytes[i] {
                    b'\\' if escapes => i = (i + 2).min(sql.len()),
                    b'\'' if bytes.get(i + 1) == Some(&b'\'') => i += 2,
                    b'\'' => {
                        i += 1;
                        break;
                    }
                    _ => i += 1,
                }
            }
            i = ceil_char_boundary(sql, i);
            tokens.push(Token {
                kind: Kind::Str,
                start,
                end: i,
            });
            continue;
        }
        // Quoted identifiers.
        let close = match c {
            '"' => Some('"'),
            '`' if flavor.backtick_and_brackets => Some('`'),
            '[' if flavor.backtick_and_brackets => Some(']'),
            _ => None,
        };
        if let Some(close) = close {
            i += 1;
            let mut name = String::new();
            while i < sql.len() {
                let ch = sql[i..].chars().next().expect("in bounds");
                if ch == close {
                    if close != ']' && sql[i + 1..].starts_with(close) {
                        name.push(close);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                name.push(ch);
                i += ch.len_utf8();
            }
            tokens.push(Token {
                kind: Kind::Quoted(name),
                start,
                end: i,
            });
            continue;
        }
        // Dollar quotes: $$ or $tag$ where tag is an identifier.
        if c == '$' && flavor.dollar_quotes {
            let rest = &sql[i + 1..];
            let tag_len = rest
                .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                .unwrap_or(rest.len());
            let tag_ok = rest[..tag_len]
                .chars()
                .next()
                .is_none_or(|ch| !ch.is_ascii_digit());
            if tag_ok && rest[tag_len..].starts_with('$') {
                let delim = &sql[i..i + tag_len + 2];
                let body_start = i + delim.len();
                let end = sql[body_start..]
                    .find(delim)
                    .map_or(sql.len(), |p| body_start + p + delim.len());
                tokens.push(Token {
                    kind: Kind::Dollar,
                    start,
                    end,
                });
                i = end;
                continue;
            }
        }
        if is_word_char(c) {
            while i < sql.len() {
                let ch = sql[i..].chars().next().expect("in bounds");
                if !is_word_char(ch) {
                    break;
                }
                i += ch.len_utf8();
            }
            tokens.push(Token {
                kind: Kind::Word,
                start,
                end: i,
            });
            continue;
        }
        i += c.len_utf8();
        tokens.push(Token {
            kind: Kind::Punct(c),
            start,
            end: i,
        });
    }
    tokens
}

fn ceil_char_boundary(s: &str, mut i: usize) -> usize {
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i.min(s.len())
}

/// Split a token stream into statements at top-level `;`.
pub(crate) fn statements(tokens: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, t) in tokens.iter().enumerate() {
        match t.kind {
            Kind::Punct('(') => depth += 1,
            Kind::Punct(')') => depth -= 1,
            Kind::Punct(';') if depth <= 0 => {
                if i > start {
                    out.push(&tokens[start..i]);
                }
                start = i + 1;
                depth = 0;
            }
            _ => {}
        }
    }
    if start < tokens.len() {
        out.push(&tokens[start..]);
    }
    out
}

/// Index of the `)` matching the `(` at `open`, or `None` if unbalanced.
pub(crate) fn matching_paren(tokens: &[Token], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (i, t) in tokens.iter().enumerate().skip(open) {
        match t.kind {
            Kind::Punct('(') => depth += 1,
            Kind::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Split `tokens` at commas that are not nested in parentheses.
pub(crate) fn split_top_level_commas(tokens: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, t) in tokens.iter().enumerate() {
        match t.kind {
            Kind::Punct('(') => depth += 1,
            Kind::Punct(')') => depth -= 1,
            Kind::Punct(',') if depth == 0 => {
                out.push(&tokens[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&tokens[start..]);
    out
}

/// Source text spanned by a non-empty token slice, trimmed.
pub(crate) fn span_text<'a>(sql: &'a str, tokens: &[Token]) -> &'a str {
    match (tokens.first(), tokens.last()) {
        (Some(a), Some(b)) => sql[a.start..b.end].trim(),
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(sql: &str, flavor: Flavor) -> Vec<String> {
        tokenize(sql, flavor)
            .iter()
            .map(|t| match &t.kind {
                Kind::Quoted(n) => format!("\"{n}\""),
                _ => t.text(sql).to_string(),
            })
            .collect()
    }

    #[test]
    fn skips_comments_and_keeps_literals_whole() {
        let sql = "SELECT 'a;b' -- c;d\n/* x /* nested */ y */ , \"Q\"\"x\" ;";
        assert_eq!(
            words(sql, Flavor::POSTGRES),
            vec!["SELECT", "'a;b'", ",", "\"Q\"x\"", ";"]
        );
    }

    #[test]
    fn dollar_quotes_and_e_strings() {
        let sql = "DO $b$ GRANT x TO y; $b$; SELECT E'it\\'s', $$a$$, $1";
        let toks = tokenize(sql, Flavor::POSTGRES);
        let stmts = statements(&toks);
        assert_eq!(stmts.len(), 2);
        assert_eq!(stmts[0][1].kind, Kind::Dollar);
        assert_eq!(stmts[1][1].text(sql), "E'it\\'s'");
        assert_eq!(stmts[1][3].kind, Kind::Dollar);
        assert_eq!(stmts[1][5].text(sql), "$1");
    }

    #[test]
    fn sqlite_brackets_backticks_and_unterminated_input() {
        assert_eq!(
            words("[a b] `c``d` 'open", Flavor::SQLITE),
            vec!["\"a b\"", "\"c`d\"", "'open"]
        );
        // Multi-byte text inside an unterminated literal never panics.
        let _ = tokenize("'café", Flavor::SQLITE);
        let _ = tokenize("E'é\\", Flavor::POSTGRES);
    }

    #[test]
    fn paren_helpers() {
        let sql = "t (a int, b numeric(10, 2), CHECK (a > 0))";
        let toks = tokenize(sql, Flavor::SQLITE);
        let close = matching_paren(&toks, 1).unwrap();
        assert_eq!(close, toks.len() - 1);
        let items = split_top_level_commas(&toks[2..close]);
        let texts: Vec<_> = items.iter().map(|i| span_text(sql, i)).collect();
        assert_eq!(texts, vec!["a int", "b numeric(10, 2)", "CHECK (a > 0)"]);
    }
}
