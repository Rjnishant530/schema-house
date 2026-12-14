//! DBML tokens.
//!
//! The lexer never fails: an unterminated string, expression or block
//! comment becomes a warning and a token running to the end of the line (or
//! of the input), and any character it does not know becomes a
//! [`Tok::Punct`] the parser then reports. It is pull-based, so even an
//! 8 MiB input never holds more than a few tokens in memory at once.

use std::collections::VecDeque;

use crate::{MAX_WARNING_CHARS, MAX_WARNINGS, Warning};

/// Collects warnings, keeping at most [`MAX_WARNINGS`] of them plus one
/// saying the rest were suppressed.
#[derive(Debug, Default)]
pub(crate) struct Sink {
    pub warnings: Vec<Warning>,
    suppressed: bool,
}

impl Sink {
    pub fn warn(&mut self, line: usize, message: impl Into<String>) {
        if self.warnings.len() < MAX_WARNINGS {
            let message = sh_model::truncate_chars(&message.into(), MAX_WARNING_CHARS - 1);
            self.warnings.push(Warning { line, message });
        } else if !self.suppressed {
            self.suppressed = true;
            self.warnings.push(Warning {
                line: 0,
                message: format!("more than {MAX_WARNINGS} warnings; the rest were suppressed"),
            });
        }
    }
}

/// `text` shortened for a warning and wrapped in backticks, so input is
/// never echoed at length.
pub(crate) fn short(text: &str) -> String {
    format!("`{}`", sh_model::truncate_chars(text, 60))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tok {
    /// A bare word (`users`, `varchar`, `not`).
    Ident(String),
    /// `"double quoted"` identifier, unescaped.
    Quoted(String),
    /// `'string'` or `'''multi-line string'''`, processed.
    Str(String),
    /// `` `expression` ``, unescaped.
    Expr(String),
    /// `12`, `-3`, `0.5`.
    Number(String),
    /// `#` followed by letters and digits (`#3498db`), validated later.
    Color(String),
    /// `<>`.
    ManyToMany,
    /// Any other single character: `{ } [ ] ( ) , : . < > - ? ~` and junk.
    Punct(char),
    Newline,
    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub tok: Tok,
    /// 1-based line of the token's first character.
    pub line: usize,
    /// Byte range in the source.
    pub start: usize,
    pub end: usize,
}

impl Token {
    pub fn is_punct(&self, c: char) -> bool {
        self.tok == Tok::Punct(c)
    }

    /// Whether this is the bare word `kw`, ignoring ASCII case.
    pub fn is_kw(&self, kw: &str) -> bool {
        matches!(&self.tok, Tok::Ident(s) if s.eq_ignore_ascii_case(kw))
    }

    /// The identifier text of a bare or quoted name.
    pub fn name(&self) -> Option<&str> {
        match &self.tok {
            Tok::Ident(s) | Tok::Quoted(s) => Some(s),
            _ => None,
        }
    }

    /// Short description for warnings.
    pub fn describe(&self) -> String {
        match &self.tok {
            Tok::Ident(s) | Tok::Number(s) | Tok::Color(s) => short(s),
            Tok::Quoted(s) => short(&format!("\"{s}\"")),
            Tok::Str(_) => "string".into(),
            Tok::Expr(_) => "expression".into(),
            Tok::ManyToMany => "`<>`".into(),
            Tok::Punct(c) => format!("`{c}`"),
            Tok::Newline => "end of line".into(),
            Tok::Eof => "end of input".into(),
        }
    }
}

pub(crate) struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    line: usize,
    buf: VecDeque<Token>,
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$' || (!c.is_ascii() && c.is_alphanumeric())
}

impl<'a> Lexer<'a> {
    /// Lexes `src` from byte `pos`, which is on 1-based line `line`.
    pub fn new(src: &'a str, pos: usize, line: usize) -> Self {
        Lexer {
            src,
            pos,
            line,
            buf: VecDeque::new(),
        }
    }

    pub fn src(&self) -> &'a str {
        self.src
    }

    /// The `n`-th upcoming token (0 = next).
    pub fn peek(&mut self, n: usize, sink: &mut Sink) -> &Token {
        while self.buf.len() <= n {
            let t = self.lex(sink);
            self.buf.push_back(t);
        }
        &self.buf[n]
    }

    pub fn next(&mut self, sink: &mut Sink) -> Token {
        match self.buf.pop_front() {
            Some(t) => t,
            None => self.lex(sink),
        }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek_char(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn peek_char2(&self) -> Option<char> {
        self.rest().chars().nth(1)
    }

    fn bump_char(&mut self) -> Option<char> {
        let c = self.peek_char()?;
        self.pos += c.len_utf8();
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn lex(&mut self, sink: &mut Sink) -> Token {
        loop {
            let Some(c) = self.peek_char() else {
                return Token {
                    tok: Tok::Eof,
                    line: self.line,
                    start: self.pos,
                    end: self.pos,
                };
            };
            if c == '\n' {
                let (start, line) = (self.pos, self.line);
                self.bump_char();
                return Token {
                    tok: Tok::Newline,
                    line,
                    start,
                    end: self.pos,
                };
            }
            if c.is_whitespace() {
                self.bump_char();
                continue;
            }
            if self.rest().starts_with("//") {
                while self.peek_char().is_some_and(|c| c != '\n') {
                    self.bump_char();
                }
                continue;
            }
            if self.rest().starts_with("/*") {
                let line = self.line;
                self.pos += 2;
                match self.rest().find("*/") {
                    Some(end) => {
                        let body = &self.rest()[..end];
                        self.line += body.matches('\n').count();
                        self.pos += end + 2;
                    }
                    None => {
                        sink.warn(
                            line,
                            "unterminated `/*` comment runs to the end of the input",
                        );
                        self.line += self.rest().matches('\n').count();
                        self.pos = self.src.len();
                    }
                }
                continue;
            }
            break;
        }

        let start = self.pos;
        let line = self.line;
        let c = self.peek_char().unwrap_or(' ');
        let tok = match c {
            '\'' if self.rest().starts_with("'''") => {
                self.pos += 3;
                Tok::Str(self.multi_line_string(line, sink))
            }
            '\'' | '"' => {
                self.bump_char();
                let text = self.quoted(c, line, sink);
                if c == '\'' {
                    Tok::Str(text)
                } else {
                    Tok::Quoted(text)
                }
            }
            '`' => {
                self.bump_char();
                Tok::Expr(self.expression(line, sink))
            }
            '#' => {
                self.bump_char();
                let word = self.word();
                if word.is_empty() {
                    Tok::Punct('#')
                } else {
                    Tok::Color(format!("#{word}"))
                }
            }
            '<' if self.peek_char2() == Some('>') => {
                self.pos += 2;
                Tok::ManyToMany
            }
            '-' if self.peek_char2().is_some_and(|c| c.is_ascii_digit()) => {
                self.bump_char();
                match self.word_or_number() {
                    Tok::Number(n) => Tok::Number(format!("-{n}")),
                    _ => {
                        // `-1abc`: a `-` followed by a word; re-lex the word.
                        self.pos = start + 1;
                        Tok::Punct('-')
                    }
                }
            }
            c if is_word_char(c) => self.word_or_number(),
            c => {
                self.bump_char();
                Tok::Punct(c)
            }
        };
        Token {
            tok,
            line,
            start,
            end: self.pos,
        }
    }

    fn word(&mut self) -> String {
        let start = self.pos;
        while self.peek_char().is_some_and(is_word_char) {
            self.bump_char();
        }
        self.src[start..self.pos].to_owned()
    }

    fn word_or_number(&mut self) -> Tok {
        let word = self.word();
        if word.bytes().all(|b| b.is_ascii_digit()) {
            let mut number = word;
            if self.peek_char() == Some('.')
                && self.peek_char2().is_some_and(|c| c.is_ascii_digit())
            {
                self.bump_char();
                let frac = self.word();
                if frac.bytes().all(|b| b.is_ascii_digit()) {
                    number.push('.');
                    number.push_str(&frac);
                } else {
                    return Tok::Ident(format!("{number}.{frac}"));
                }
            }
            Tok::Number(number)
        } else {
            Tok::Ident(word)
        }
    }

    /// A `'...'` or `"..."` body (opening quote consumed). `\<quote>` and
    /// `\\` are escapes; any other backslash is kept. A line break before
    /// the closing quote ends the token with a warning.
    fn quoted(&mut self, quote: char, line: usize, sink: &mut Sink) -> String {
        let mut out = String::new();
        loop {
            match self.peek_char() {
                None | Some('\n') => {
                    let what = if quote == '"' {
                        "quoted name"
                    } else {
                        "string"
                    };
                    sink.warn(line, format!("unterminated {what}"));
                    return out;
                }
                Some(c) if c == quote => {
                    self.bump_char();
                    return out;
                }
                Some('\\') => {
                    self.bump_char();
                    match self.peek_char() {
                        Some(n) if n == quote || n == '\\' => {
                            self.bump_char();
                            out.push(n);
                        }
                        _ => out.push('\\'),
                    }
                }
                Some(c) => {
                    self.bump_char();
                    out.push(c);
                }
            }
        }
    }

    /// A `` `...` `` body (opening backtick consumed). May span lines;
    /// `` \` `` and `\\` are escapes.
    fn expression(&mut self, line: usize, sink: &mut Sink) -> String {
        let mut out = String::new();
        loop {
            match self.bump_char() {
                None => {
                    sink.warn(
                        line,
                        "unterminated `` ` `` expression runs to the end of the input",
                    );
                    return out;
                }
                Some('`') => return out,
                Some('\\') => match self.peek_char() {
                    Some(n @ ('`' | '\\')) => {
                        self.bump_char();
                        out.push(n);
                    }
                    _ => out.push('\\'),
                },
                Some(c) => out.push(c),
            }
        }
    }

    /// A `'''...'''` body (opening quotes consumed), processed by
    /// [`process_multi_line`].
    fn multi_line_string(&mut self, line: usize, sink: &mut Sink) -> String {
        let start = self.pos;
        loop {
            if self.rest().starts_with("'''") {
                let raw = &self.src[start..self.pos];
                self.pos += 3;
                return process_multi_line(raw);
            }
            match self.bump_char() {
                None => {
                    sink.warn(
                        line,
                        "unterminated `'''` string runs to the end of the input",
                    );
                    return process_multi_line(&self.src[start..]);
                }
                Some('\\') => {
                    self.bump_char();
                }
                Some(_) => {}
            }
        }
    }
}

/// Processes the raw text between `'''` delimiters.
///
/// Block style (nothing but whitespace after the opening `'''` on its
/// line): that first line and a whitespace-only last line are dropped, and
/// the smallest indentation of the non-blank lines is removed from every
/// line. Inline style (text right after the opening `'''`) is kept as is.
/// Then `\` before a line break joins the lines, and `\\` and `\'` are
/// unescaped.
pub(crate) fn process_multi_line(raw: &str) -> String {
    let mut lines: Vec<&str> = raw.split('\n').collect();
    let block = lines.len() > 1 && lines[0].trim().is_empty();
    let text = if block {
        lines.remove(0);
        if lines.len() > 1 && lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        let indent = lines
            .iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
            .min()
            .unwrap_or(0);
        lines
            .iter()
            .map(|l| {
                if l.len() >= indent && l.is_char_boundary(indent) {
                    &l[indent..]
                } else {
                    l.trim_start_matches([' ', '\t'])
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        raw.to_owned()
    };
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\n') => {}
                Some(n @ ('\\' | '\'')) => out.push(n),
                Some(n) => {
                    out.push('\\');
                    out.push(n);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(src: &str) -> (Vec<Tok>, Vec<Warning>) {
        let mut sink = Sink::default();
        let mut lx = Lexer::new(src, 0, 1);
        let mut out = Vec::new();
        loop {
            let t = lx.next(&mut sink);
            if t.tok == Tok::Eof {
                break;
            }
            out.push(t.tok);
        }
        (out, sink.warnings)
    }

    #[test]
    fn lexes_every_token_kind() {
        let (t, w) = toks("Table \"a b\" 'x\\'y' `f(1)` -12 3.5 #fff <> > ? // c\n/* d */ é_1");
        assert!(w.is_empty());
        assert_eq!(
            t,
            [
                Tok::Ident("Table".into()),
                Tok::Quoted("a b".into()),
                Tok::Str("x'y".into()),
                Tok::Expr("f(1)".into()),
                Tok::Number("-12".into()),
                Tok::Number("3.5".into()),
                Tok::Color("#fff".into()),
                Tok::ManyToMany,
                Tok::Punct('>'),
                Tok::Punct('?'),
                Tok::Newline,
                Tok::Ident("é_1".into()),
            ]
        );
    }

    #[test]
    fn dotted_names_are_separate_tokens() {
        let (t, _) = toks("s.t.c 1.x");
        assert_eq!(t.len(), 8);
        assert_eq!(t[5], Tok::Number("1".into()));
        assert_eq!(t[6], Tok::Punct('.'));
    }

    #[test]
    fn unterminated_constructs_warn_with_their_line() {
        for src in ["\n'abc\n", "\n\"abc", "\n`abc", "\n'''abc", "\n/* abc"] {
            let (_, w) = toks(src);
            assert_eq!(w.len(), 1, "{src:?}");
            assert_eq!(w[0].line, 2, "{src:?}");
        }
    }

    #[test]
    fn multi_line_block_style_is_dedented_and_inline_style_kept() {
        assert_eq!(process_multi_line("\n    a\n      b\n    "), "a\n  b");
        assert_eq!(process_multi_line("a\n  b"), "a\n  b");
        assert_eq!(process_multi_line("x \\\ny"), "x y");
        assert_eq!(process_multi_line("\\\\ \\' \\n"), "\\ ' \\n");
        assert_eq!(process_multi_line(""), "");
    }

    #[test]
    fn sink_caps_warnings() {
        let mut sink = Sink::default();
        for _ in 0..MAX_WARNINGS * 2 {
            sink.warn(1, "x".repeat(1000));
        }
        assert_eq!(sink.warnings.len(), MAX_WARNINGS + 1);
        assert!(
            sink.warnings
                .iter()
                .all(|w| w.message.chars().count() <= MAX_WARNING_CHARS)
        );
    }
}
