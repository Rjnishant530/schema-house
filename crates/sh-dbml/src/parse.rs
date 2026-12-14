//! Recursive-descent DBML parser (U1, KTD2).
//!
//! Two phases: the grammar pass reads the whole file into raw items
//! (tables, refs, enums, groups) without resolving any name, then the build
//! pass resolves aliases and refs and maps everything to a [`SchemaModel`]
//! with the KTD3 rules. Every loop consumes at least one token per
//! iteration and nothing recurses on input nesting, so no input can hang or
//! overflow the stack.

use std::collections::{BTreeMap, BTreeSet};

use sh_model::limits::is_valid_color;
use sh_model::{
    CheckConstraint, Column, Dialect, EnumType, FkAction, ForeignKey, Index, PrimaryKey,
    QualifiedName, SchemaModel, Table, UniqueConstraint,
};

use crate::lexer::{Lexer, Sink, Tok, Token, short};
use crate::mapping::{
    DESC_SUFFIX, IndexPart, default_index_name, fk_action_from_word, increment_identity,
    schema_for, sql_string_literal,
};
use crate::{DbmlImport, GroupHint, Hints, MAX_DBML_BYTES, MAX_NESTING_DEPTH, ProjectInfo};

/// Parses DBML `text`, resolving unqualified names with `dialect`'s default
/// schema. Never fails: problems become [`crate::Warning`]s.
///
/// The `Project { database_type }` value is reported in
/// [`DbmlImport::project`] but does not change the dialect used here; a
/// caller that wants it to can map it with
/// [`crate::dialect_from_database_type`] and parse again.
pub fn parse(text: &str, dialect: Dialect) -> DbmlImport {
    let mut sink = Sink::default();
    if text.len() > MAX_DBML_BYTES {
        sink.warn(
            0,
            format!(
                "the file is larger than {} MiB and was not read",
                MAX_DBML_BYTES / (1024 * 1024)
            ),
        );
        return DbmlImport {
            warnings: sink.warnings,
            ..DbmlImport::default()
        };
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let normalized;
    let text = if text.contains('\r') {
        normalized = text.replace("\r\n", "\n");
        normalized.as_str()
    } else {
        text
    };

    let (start, line) = front_matter_end(text, &mut sink);
    let mut p = Parser {
        lx: Lexer::new(text, start, line),
        sink,
        file: RawFile::default(),
    };
    p.file_items();
    let Parser { file, mut sink, .. } = p;
    let mut import = build(file, dialect, &mut sink);
    let mut warnings = sink.warnings;
    warnings.sort_by_key(|w| w.line);
    import.warnings = warnings;
    import
}

/// Skips a YAML front matter block (`---` lines at the very start).
fn front_matter_end(text: &str, sink: &mut Sink) -> (usize, usize) {
    let mut lines = text.split_inclusive('\n');
    if lines.next().is_none_or(|l| l.trim_end() != "---") {
        return (0, 1);
    }
    let mut offset = text.split_inclusive('\n').next().map_or(0, str::len);
    let mut line = 2;
    for l in lines {
        offset += l.len();
        line += 1;
        if l.trim_end() == "---" {
            sink.warn(1, "YAML front matter is not supported; skipped");
            return (offset, line);
        }
    }
    (0, 1)
}

// ---------------------------------------------------------------------------
// Raw items (grammar pass output)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct RawFile {
    project: ProjectInfo,
    tables: Vec<RawTable>,
    refs: Vec<RawRef>,
    enums: Vec<RawEnum>,
    groups: Vec<RawGroup>,
}

#[derive(Debug, Default)]
struct RawTable {
    path: Vec<String>,
    alias: Option<String>,
    line: usize,
    color: Option<(String, usize)>,
    note: Option<String>,
    columns: Vec<RawColumn>,
    indexes: Vec<RawIndex>,
    checks: Vec<CheckConstraint>,
}

#[derive(Debug, Default)]
struct RawColumn {
    name: String,
    data_type: String,
    line: usize,
    pk: bool,
    nullable: Option<bool>,
    unique: bool,
    increment: bool,
    default: Option<String>,
    note: Option<String>,
}

#[derive(Debug)]
enum IndexItem {
    Column(String),
    Expression(String),
}

#[derive(Debug)]
struct RawIndex {
    items: Vec<(IndexItem, bool)>,
    pk: bool,
    unique: bool,
    name: Option<String>,
    method: Option<String>,
    line: usize,
}

#[derive(Debug, Clone)]
struct Endpoint {
    /// `[table]` or `[schema, table]`.
    table: Vec<String>,
    columns: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefOp {
    /// `>`: many-to-one, the left side holds the FK.
    ManyToOne,
    /// `<`: one-to-many, the right side holds the FK.
    OneToMany,
    /// `-`: one-to-one, the second endpoint holds the FK.
    OneToOne,
    /// `<>`: many-to-many, not representable.
    ManyToMany,
}

#[derive(Debug)]
struct RawRef {
    name: Option<String>,
    left: Endpoint,
    op: RefOp,
    right: Endpoint,
    on_delete: FkAction,
    on_update: FkAction,
    line: usize,
}

#[derive(Debug)]
struct RawEnum {
    path: Vec<String>,
    values: Vec<String>,
    line: usize,
}

#[derive(Debug)]
struct RawGroup {
    name: String,
    color: Option<String>,
    note: Option<String>,
    tables: Vec<(Vec<String>, usize)>,
}

#[derive(Debug)]
enum Value {
    Str(String),
    Expr(String),
    Number(String),
    Color(String),
    /// One or more bare words joined by single spaces, original case.
    Words(String),
    Ref(RefOp, Endpoint),
}

#[derive(Debug)]
struct Setting {
    /// Lowercase words joined by single spaces (`not null`).
    key: String,
    value: Option<Value>,
    line: usize,
}

impl Setting {
    fn label(&self) -> String {
        short(&self.key)
    }
}

// ---------------------------------------------------------------------------
// Grammar pass
// ---------------------------------------------------------------------------

struct Parser<'a> {
    lx: Lexer<'a>,
    sink: Sink,
    file: RawFile,
}

/// Top-level keywords that, at the start of a line inside a table, mean the
/// table's closing `}` is missing.
const BLOCK_KEYWORDS: [&str; 4] = ["table", "enum", "tablegroup", "project"];

impl Parser<'_> {
    fn peek(&mut self) -> &Token {
        self.lx.peek(0, &mut self.sink)
    }

    fn peek_n(&mut self, n: usize) -> &Token {
        self.lx.peek(n, &mut self.sink)
    }

    fn bump(&mut self) -> Token {
        self.lx.next(&mut self.sink)
    }

    fn at_punct(&mut self, c: char) -> bool {
        self.peek().is_punct(c)
    }

    fn eat_punct(&mut self, c: char) -> bool {
        if self.at_punct(c) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn at_line_end(&mut self) -> bool {
        matches!(self.peek().tok, Tok::Newline | Tok::Eof)
    }

    fn skip_newlines(&mut self) {
        while self.peek().tok == Tok::Newline {
            self.bump();
        }
    }

    fn warn(&mut self, line: usize, message: impl Into<String>) {
        self.sink.warn(line, message);
    }

    /// Skips to the end of the line, consuming the line break.
    fn skip_line(&mut self) {
        self.skip_to_line_end(true);
    }

    /// Skips to the end of the line, consuming the line break only when
    /// `consume_newline` (otherwise it is left for `end_line`). A `{` on the
    /// way skips its whole block. Stops before a `}` that would close the
    /// enclosing block.
    fn skip_to_line_end(&mut self, consume_newline: bool) {
        loop {
            let t = self.peek().clone();
            match t.tok {
                Tok::Eof | Tok::Punct('}') => return,
                Tok::Newline => {
                    if consume_newline {
                        self.bump();
                    }
                    return;
                }
                Tok::Punct('{') => {
                    self.bump();
                    self.skip_block(t.line);
                }
                _ => {
                    self.bump();
                }
            }
        }
    }

    /// Skips to the `}` matching an already consumed `{` opened on
    /// `open_line`, warning once when nesting exceeds the cap.
    fn skip_block(&mut self, open_line: usize) {
        let mut depth = 1usize;
        let mut warned = false;
        loop {
            let t = self.bump();
            match t.tok {
                Tok::Eof => {
                    self.warn(open_line, "`{` is not closed before the end of the input");
                    return;
                }
                Tok::Punct('{') => {
                    depth += 1;
                    if depth > MAX_NESTING_DEPTH && !warned {
                        warned = true;
                        self.warn(
                            t.line,
                            format!("braces nest deeper than {MAX_NESTING_DEPTH} levels; skipped"),
                        );
                    }
                }
                Tok::Punct('}') => {
                    depth -= 1;
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    /// Skips an unsupported block: its header up to `{`, then the block.
    fn skip_unsupported_block(&mut self) {
        loop {
            let t = self.peek().clone();
            match t.tok {
                Tok::Eof => return,
                Tok::Punct('{') => {
                    self.bump();
                    self.skip_block(t.line);
                    return;
                }
                Tok::Newline => {
                    // Allow the `{` on the next line.
                    let mut n = 0;
                    while self.peek_n(n).tok == Tok::Newline {
                        n += 1;
                    }
                    if self.peek_n(n).is_punct('{') {
                        self.skip_newlines();
                    } else {
                        self.bump();
                        return;
                    }
                }
                Tok::Punct('}') => return,
                _ => {
                    self.bump();
                }
            }
        }
    }

    /// Expects the end of a line (or a closing `}`); otherwise warns and
    /// skips the rest of the line.
    fn end_line(&mut self, what: &str) {
        let t = self.peek().clone();
        match t.tok {
            Tok::Newline => {
                self.bump();
            }
            Tok::Eof | Tok::Punct('}') => {}
            _ => {
                self.warn(
                    t.line,
                    format!(
                        "unexpected {} after {what}; rest of line skipped",
                        t.describe()
                    ),
                );
                self.skip_line();
            }
        }
    }

    /// `{` (possibly on a following line). Warns and returns `false` when
    /// it is missing.
    fn open_brace(&mut self, what: &str, line: usize) -> bool {
        let mut n = 0;
        while self.peek_n(n).tok == Tok::Newline {
            n += 1;
        }
        if self.peek_n(n).is_punct('{') {
            self.skip_newlines();
            self.bump();
            true
        } else {
            let t = self.peek().clone();
            self.warn(
                line,
                format!(
                    "expected `{{` after {what}, found {}; skipped",
                    t.describe()
                ),
            );
            self.skip_line();
            false
        }
    }

    fn file_items(&mut self) {
        loop {
            self.skip_newlines();
            let t = self.peek().clone();
            let kw = match &t.tok {
                Tok::Eof => return,
                Tok::Ident(s) => s.to_ascii_lowercase(),
                _ => {
                    self.warn(t.line, format!("unexpected {}; line skipped", t.describe()));
                    if t.is_punct('}') {
                        self.bump();
                    }
                    self.skip_line();
                    continue;
                }
            };
            match kw.as_str() {
                "project" => {
                    self.bump();
                    self.project(t.line);
                }
                "table" => {
                    self.bump();
                    self.table(t.line);
                }
                "ref" => {
                    self.bump();
                    self.top_ref(t.line);
                }
                "enum" => {
                    self.bump();
                    self.enum_block(t.line);
                }
                "tablegroup" => {
                    self.bump();
                    self.group(t.line);
                }
                "use" | "reuse" => {
                    self.warn(
                        t.line,
                        format!(
                            "{} imports from other files are not supported; skipped",
                            short(&kw)
                        ),
                    );
                    self.skip_line();
                }
                "note" => {
                    self.warn(t.line, "sticky note blocks are not supported; skipped");
                    self.bump();
                    self.skip_unsupported_block();
                }
                _ => {
                    let what = match t.name() {
                        Some(s) => short(s),
                        None => t.describe(),
                    };
                    // Something with a block is an unsupported construct
                    // (Records, TablePartial, DiagramView, Metadata, Dep, ...).
                    let mut n = 1;
                    let mut has_block = false;
                    loop {
                        let tok = &self.peek_n(n).tok;
                        match tok {
                            Tok::Punct('{') => {
                                has_block = true;
                                break;
                            }
                            Tok::Newline | Tok::Eof => break,
                            _ => n += 1,
                        }
                        if n > 64 {
                            break;
                        }
                    }
                    if has_block {
                        self.warn(t.line, format!("{what} blocks are not supported; skipped"));
                        self.skip_unsupported_block();
                    } else {
                        self.warn(t.line, format!("unexpected {what}; line skipped"));
                        self.skip_line();
                    }
                }
            }
        }
    }

    /// `name` or `schema.name` (bare or quoted parts). More than two parts
    /// keep the last two.
    fn name_path(&mut self) -> Option<Vec<String>> {
        let first = self.peek().name()?.to_owned();
        self.bump();
        let mut parts = vec![first];
        while self.at_punct('.') && self.peek_n(1).name().is_some() {
            self.bump();
            let part = self.bump().name().unwrap_or_default().to_owned();
            parts.push(part);
        }
        if parts.len() > 2 {
            let keep = parts.split_off(parts.len() - 2);
            parts = keep;
        }
        Some(parts)
    }

    /// A string value (`'...'`, or `"..."` leniently).
    fn string_value(&mut self) -> Option<String> {
        match &self.peek().tok {
            Tok::Str(s) | Tok::Quoted(s) => {
                let s = s.clone();
                self.bump();
                Some(s)
            }
            _ => None,
        }
    }

    /// After a `Note` keyword: `: 'text'` or `{ 'text' }`.
    fn note_value(&mut self, line: usize) -> Option<String> {
        if self.eat_punct(':') {
            let value = self.string_value();
            if value.is_none() {
                self.warn(line, "`Note` needs a string value; skipped");
                self.skip_line();
            } else {
                self.end_line("the note");
            }
            return value;
        }
        if self.eat_punct('{') {
            self.skip_newlines();
            let value = self.string_value();
            self.skip_newlines();
            if value.is_some() && self.eat_punct('}') {
                self.end_line("the note");
                return value;
            }
            self.warn(line, "`Note { ... }` must hold one string; skipped");
            self.skip_block(line);
            return None;
        }
        None
    }

    /// Whether the next token is `Note` followed by `:` or `{`.
    fn at_note(&mut self) -> bool {
        self.peek().is_kw("note") && (self.peek_n(1).is_punct(':') || self.peek_n(1).is_punct('{'))
    }

    // -- settings -----------------------------------------------------------

    /// `[ setting, setting: value, ... ]` (at the `[`). Line breaks are
    /// allowed only right after `[` or `,` and before `]`; anything else
    /// ends the list with a warning so one broken list cannot swallow the
    /// lines after it.
    fn settings(&mut self) -> Vec<Setting> {
        let open = self.bump();
        let mut out = Vec::new();
        let mut expect_item = true;
        loop {
            if self.peek().tok == Tok::Newline {
                let mut n = 0;
                while self.peek_n(n).tok == Tok::Newline {
                    n += 1;
                }
                let next = self.peek_n(n).clone();
                if expect_item || next.is_punct(']') || next.is_punct(',') {
                    self.skip_newlines();
                } else {
                    self.warn(open.line, "`[` is not closed on its line");
                    return out;
                }
            }
            let t = self.peek().clone();
            match &t.tok {
                Tok::Punct(']') => {
                    self.bump();
                    return out;
                }
                Tok::Eof | Tok::Punct('{') | Tok::Punct('}') | Tok::Newline => {
                    self.warn(open.line, "`[` is not closed");
                    return out;
                }
                Tok::Punct(',') => {
                    self.bump();
                    expect_item = true;
                }
                Tok::Ident(_) if expect_item => {
                    let mut words = Vec::new();
                    while let Tok::Ident(w) = &self.peek().tok {
                        words.push(w.to_ascii_lowercase());
                        self.bump();
                    }
                    let key = words.join(" ");
                    let value = if self.eat_punct(':') {
                        match self.setting_value(&key, t.line) {
                            Some(v) => Some(v),
                            None => {
                                self.skip_setting();
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    out.push(Setting {
                        key,
                        value,
                        line: t.line,
                    });
                    expect_item = false;
                }
                _ => {
                    self.warn(
                        t.line,
                        format!("unexpected {} in settings; skipped", t.describe()),
                    );
                    self.skip_setting();
                }
            }
        }
    }

    /// Skips to the next `,` or `]` of the current settings list, without
    /// consuming it, tracking nested brackets.
    fn skip_setting(&mut self) {
        let mut depth = 0usize;
        let mut warned = false;
        loop {
            let t = self.peek().clone();
            match t.tok {
                Tok::Eof | Tok::Newline | Tok::Punct('{') | Tok::Punct('}') => return,
                Tok::Punct(',') | Tok::Punct(']') if depth == 0 => return,
                Tok::Punct('[') => {
                    depth += 1;
                    if depth > MAX_NESTING_DEPTH && !warned {
                        warned = true;
                        self.warn(
                            t.line,
                            format!("brackets nest deeper than {MAX_NESTING_DEPTH} levels"),
                        );
                    }
                }
                Tok::Punct(']') => depth -= 1,
                _ => {}
            }
            self.bump();
        }
    }

    fn setting_value(&mut self, key: &str, line: usize) -> Option<Value> {
        if key == "ref" {
            let op = self.ref_op()?;
            let to = self.endpoint(line)?;
            return Some(Value::Ref(op, to));
        }
        let t = self.peek().clone();
        let value = match t.tok {
            Tok::Str(s) | Tok::Quoted(s) => Value::Str(s),
            Tok::Expr(s) => Value::Expr(s),
            Tok::Number(s) => Value::Number(s),
            Tok::Color(s) => Value::Color(s),
            Tok::Ident(_) => {
                let mut words = Vec::new();
                while let Tok::Ident(w) = &self.peek().tok {
                    words.push(w.clone());
                    self.bump();
                }
                return Some(Value::Words(words.join(" ")));
            }
            _ => {
                self.warn(
                    line,
                    format!("setting {} has no valid value; skipped", short(key)),
                );
                return None;
            }
        };
        self.bump();
        Some(value)
    }

    // -- refs ---------------------------------------------------------------

    /// `<`, `>`, `-` or `<>`, each optionally marked with `?` on either side.
    fn ref_op(&mut self) -> Option<RefOp> {
        self.eat_punct('?');
        let t = self.peek().clone();
        let op = match t.tok {
            Tok::Punct('>') => RefOp::ManyToOne,
            Tok::Punct('<') => RefOp::OneToMany,
            Tok::Punct('-') => RefOp::OneToOne,
            Tok::ManyToMany => RefOp::ManyToMany,
            _ => {
                self.warn(
                    t.line,
                    format!("expected a relationship operator, found {}", t.describe()),
                );
                return None;
            }
        };
        self.bump();
        self.eat_punct('?');
        Some(op)
    }

    /// `table.column`, `schema.table.column` or `[schema.]table.(a, b)`.
    fn endpoint(&mut self, line: usize) -> Option<Endpoint> {
        let mut parts = Vec::new();
        let mut columns = None;
        loop {
            let t = self.peek().clone();
            let Some(name) = t.name() else {
                if t.is_punct('(') && !parts.is_empty() {
                    self.bump();
                    columns = Some(self.column_list(line)?);
                    break;
                }
                self.warn(
                    line,
                    format!("expected a table or column name, found {}", t.describe()),
                );
                return None;
            };
            parts.push(name.to_owned());
            self.bump();
            if !self.eat_punct('.') {
                break;
            }
        }
        let columns = match columns {
            Some(c) => c,
            None => {
                if parts.len() < 2 {
                    self.warn(
                        line,
                        format!(
                            "relationship endpoint {} names no column",
                            short(&parts.join("."))
                        ),
                    );
                    return None;
                }
                vec![parts.pop().unwrap_or_default()]
            }
        };
        if parts.len() > 2 {
            parts = parts.split_off(parts.len() - 2);
        }
        Some(Endpoint {
            table: parts,
            columns,
        })
    }

    /// `a, b)` after a consumed `(`.
    fn column_list(&mut self, line: usize) -> Option<Vec<String>> {
        let mut out = Vec::new();
        loop {
            let t = self.peek().clone();
            match &t.tok {
                Tok::Punct(')') => {
                    self.bump();
                    break;
                }
                Tok::Punct(',') => {
                    self.bump();
                }
                Tok::Ident(s) | Tok::Quoted(s) => {
                    out.push(s.clone());
                    self.bump();
                }
                _ => {
                    self.warn(
                        line,
                        format!("unexpected {} in a column list", t.describe()),
                    );
                    return None;
                }
            }
        }
        if out.is_empty() {
            self.warn(line, "empty column list");
            return None;
        }
        Some(out)
    }

    fn top_ref(&mut self, line: usize) {
        let mut name = None;
        if let Some(n) = self.peek().name() {
            name = Some(n.to_owned());
            self.bump();
        }
        if self.eat_punct(':') {
            if let Some(r) = self.ref_body(name, line) {
                self.file.refs.push(r);
            }
            self.end_line("the relationship");
            return;
        }
        if self.at_punct('{') || self.peek().tok == Tok::Newline {
            if !self.open_brace("`Ref`", line) {
                return;
            }
            loop {
                self.skip_newlines();
                let t = self.peek().clone();
                match t.tok {
                    Tok::Eof => {
                        self.warn(line, "`Ref { ... }` is not closed");
                        return;
                    }
                    Tok::Punct('}') => {
                        self.bump();
                        self.end_line("`}`");
                        return;
                    }
                    _ => {
                        if let Some(r) = self.ref_body(name.clone(), t.line) {
                            self.file.refs.push(r);
                        }
                        self.end_line("the relationship");
                    }
                }
            }
        }
        let t = self.peek().clone();
        self.warn(
            line,
            format!(
                "expected `:` or `{{` after `Ref`, found {}; skipped",
                t.describe()
            ),
        );
        self.skip_line();
    }

    /// `endpoint op endpoint [settings]`. On failure the rest of the line
    /// is skipped.
    fn ref_body(&mut self, name: Option<String>, line: usize) -> Option<RawRef> {
        let parsed = (|| {
            let left = self.endpoint(line)?;
            let op = self.ref_op()?;
            let right = self.endpoint(line)?;
            Some((left, op, right))
        })();
        let Some((left, op, right)) = parsed else {
            self.skip_to_line_end(false);
            return None;
        };
        let mut r = RawRef {
            name,
            left,
            op,
            right,
            on_delete: FkAction::NoAction,
            on_update: FkAction::NoAction,
            line,
        };
        if self.at_punct('[') {
            for s in self.settings() {
                match (s.key.as_str(), &s.value) {
                    ("delete" | "update", Some(Value::Words(w))) => {
                        match fk_action_from_word(&w.to_ascii_lowercase()) {
                            Some(a) if s.key == "delete" => r.on_delete = a,
                            Some(a) => r.on_update = a,
                            None => self.warn(
                                s.line,
                                format!("unknown referential action {}; ignored", short(w)),
                            ),
                        }
                    }
                    ("color", Some(Value::Color(_))) => {}
                    _ => self.warn(
                        s.line,
                        format!("unknown relationship setting {}; ignored", s.label()),
                    ),
                }
            }
        }
        Some(r)
    }

    // -- blocks -------------------------------------------------------------

    fn project(&mut self, line: usize) {
        if let Some(n) = self.peek().name() {
            self.file.project.name = Some(n.to_owned());
            self.bump();
        }
        if !self.open_brace("`Project`", line) {
            return;
        }
        loop {
            self.skip_newlines();
            let t = self.peek().clone();
            match &t.tok {
                Tok::Eof => {
                    self.warn(line, "`Project` is not closed");
                    return;
                }
                Tok::Punct('}') => {
                    self.bump();
                    self.end_line("`}`");
                    return;
                }
                Tok::Ident(_) if t.is_kw("note") => {
                    self.bump();
                    if self.note_value(t.line).is_none() && !self.at_line_end() {
                        self.skip_line();
                    }
                }
                Tok::Ident(key) if self.peek_n(1).is_punct(':') => {
                    let key = key.to_ascii_lowercase();
                    self.bump();
                    self.bump();
                    let value = match self.peek().tok.clone() {
                        Tok::Str(s) | Tok::Quoted(s) | Tok::Number(s) | Tok::Ident(s) => {
                            self.bump();
                            Some(s)
                        }
                        _ => None,
                    };
                    if key == "database_type" {
                        match value {
                            Some(v) => self.file.project.database_type = Some(v),
                            None => self.warn(t.line, "`database_type` needs a string value"),
                        }
                    }
                    // Other project keys are free-form metadata.
                    self.skip_line();
                }
                _ => {
                    self.warn(
                        t.line,
                        format!("unexpected {} in `Project`; line skipped", t.describe()),
                    );
                    self.skip_line();
                }
            }
        }
    }

    fn table(&mut self, line: usize) {
        let Some(path) = self.name_path() else {
            let t = self.peek().clone();
            self.warn(
                line,
                format!("expected a table name, found {}; skipped", t.describe()),
            );
            self.skip_line();
            return;
        };
        let mut table = RawTable {
            path,
            line,
            ..RawTable::default()
        };
        if self.peek().is_kw("as") {
            self.bump();
            match self.peek().name() {
                Some(a) => {
                    table.alias = Some(a.to_owned());
                    self.bump();
                }
                None => self.warn(line, "`as` needs an alias name"),
            }
        }
        if self.at_punct('[') {
            for s in self.settings() {
                match (s.key.as_str(), s.value) {
                    ("headercolor", Some(Value::Color(c))) => table.color = Some((c, s.line)),
                    ("headercolor", _) => self.warn(
                        s.line,
                        "`headercolor` needs a `#rgb` or `#rrggbb` colour; ignored",
                    ),
                    ("note", Some(Value::Str(n))) => table.note = Some(n),
                    (key, _) => self.warn(
                        s.line,
                        format!("unknown table setting {}; ignored", short(key)),
                    ),
                }
            }
        }
        if !self.open_brace("the table name", line) {
            return;
        }
        let label = short(table.path.last().map_or("", String::as_str));
        loop {
            self.skip_newlines();
            let t = self.peek().clone();
            match &t.tok {
                Tok::Eof => {
                    self.warn(line, format!("table {label} is not closed"));
                    break;
                }
                Tok::Punct('}') => {
                    self.bump();
                    self.end_line("`}`");
                    break;
                }
                Tok::Punct('~') => {
                    self.warn(
                        t.line,
                        "`~` table partial injection is not supported; skipped",
                    );
                    self.skip_line();
                }
                Tok::Ident(_) if self.at_note() => {
                    self.bump();
                    if let Some(n) = self.note_value(t.line) {
                        table.note = Some(n);
                    }
                }
                Tok::Ident(_) if t.is_kw("indexes") && self.peek_n(1).is_punct('{') => {
                    self.bump();
                    self.bump();
                    self.indexes(&mut table, t.line);
                }
                Tok::Ident(_)
                    if (t.is_kw("checks") || t.is_kw("constraints"))
                        && self.peek_n(1).is_punct('{') =>
                {
                    self.bump();
                    self.bump();
                    self.checks(&mut table, t.line);
                }
                Tok::Ident(_) if self.at_block_start() => {
                    self.warn(
                        t.line,
                        format!("missing `}}` for table {label} before this line"),
                    );
                    break;
                }
                Tok::Ident(_) | Tok::Quoted(_) => self.column(&mut table),
                _ => {
                    self.warn(
                        t.line,
                        format!("unexpected {} in table {label}; line skipped", t.describe()),
                    );
                    self.skip_line();
                }
            }
        }
        self.file.tables.push(table);
    }

    /// Whether the line starts like a new top-level block (`Table x {`,
    /// `Ref:`, ...), meaning the enclosing block's `}` is missing.
    fn at_block_start(&mut self) -> bool {
        let t = self.peek().clone();
        if t.is_kw("ref") {
            let next = self.peek_n(1).clone();
            return next.is_punct(':')
                || (next.name().is_some()
                    && (self.peek_n(2).is_punct(':') || self.peek_n(2).is_punct('{')));
        }
        if !BLOCK_KEYWORDS.iter().any(|k| t.is_kw(k)) {
            return false;
        }
        for n in 1..32 {
            match &self.peek_n(n).tok {
                Tok::Punct('{') => return true,
                Tok::Newline | Tok::Eof => return false,
                _ => {}
            }
        }
        false
    }

    /// The column's type: `"quoted"`, or a word with optional `.word`
    /// parts, one `( ... )` group and `[]` suffixes, kept verbatim.
    fn column_type(&mut self, line: usize) -> Option<String> {
        let t = self.peek().clone();
        let src = self.lx.src();
        match &t.tok {
            Tok::Quoted(s) => {
                self.bump();
                Some(s.clone())
            }
            Tok::Ident(_) => {
                self.bump();
                let mut end = t.end;
                while self.at_punct('.') && self.peek_n(1).name().is_some() {
                    self.bump();
                    end = self.bump().end;
                }
                if self.at_punct('(') {
                    let mut depth = 0usize;
                    loop {
                        let p = self.peek().clone();
                        match p.tok {
                            Tok::Punct('(') => {
                                depth += 1;
                                if depth > MAX_NESTING_DEPTH {
                                    self.warn(
                                        line,
                                        format!(
                                            "type parentheses nest deeper than {MAX_NESTING_DEPTH} levels; column skipped"
                                        ),
                                    );
                                    return None;
                                }
                            }
                            Tok::Punct(')') => {
                                depth -= 1;
                                if depth == 0 {
                                    end = p.end;
                                    self.bump();
                                    break;
                                }
                            }
                            Tok::Newline | Tok::Eof | Tok::Punct('{') | Tok::Punct('}') => {
                                self.warn(line, "unclosed `(` in a column type; column skipped");
                                return None;
                            }
                            _ => {}
                        }
                        self.bump();
                    }
                }
                while self.at_punct('[') && self.peek_n(1).is_punct(']') {
                    self.bump();
                    end = self.bump().end;
                }
                Some(src[t.start..end].to_owned())
            }
            _ => None,
        }
    }

    fn column(&mut self, table: &mut RawTable) {
        let t = self.bump();
        let name = t.name().unwrap_or_default().to_owned();
        let Some(data_type) = self.column_type(t.line) else {
            self.warn(
                t.line,
                format!("column {} has no valid type; skipped", short(&name)),
            );
            self.skip_line();
            return;
        };
        let mut col = RawColumn {
            name,
            data_type,
            line: t.line,
            ..RawColumn::default()
        };
        if self.at_punct('[') {
            for s in self.settings() {
                self.column_setting(table, &mut col, s);
            }
        }
        self.end_line("the column");
        table.columns.push(col);
    }

    fn column_setting(&mut self, table: &mut RawTable, col: &mut RawColumn, s: Setting) {
        match (s.key.as_str(), s.value) {
            ("pk" | "primary key", None) => col.pk = true,
            ("null", None) => col.nullable = Some(true),
            ("not null", None) => col.nullable = Some(false),
            ("unique", None) => col.unique = true,
            ("increment", None) => col.increment = true,
            ("default", Some(v)) => match v {
                Value::Number(n) => col.default = Some(n),
                Value::Str(s) => col.default = Some(sql_string_literal(&s)),
                Value::Expr(e) => col.default = Some(e),
                Value::Words(w)
                    if ["true", "false", "null"].contains(&w.to_ascii_lowercase().as_str()) =>
                {
                    col.default = Some(w)
                }
                _ => self.warn(s.line, "invalid `default` value; ignored"),
            },
            ("note", Some(Value::Str(n))) => col.note = Some(n),
            ("check", Some(Value::Expr(e))) => table.checks.push(CheckConstraint {
                name: None,
                expression: e,
            }),
            ("ref", Some(Value::Ref(op, to))) => self.file.refs.push(RawRef {
                name: None,
                left: Endpoint {
                    table: table.path.clone(),
                    columns: vec![col.name.clone()],
                },
                op,
                right: to,
                on_delete: FkAction::NoAction,
                on_update: FkAction::NoAction,
                line: s.line,
            }),
            (key, _) => self.warn(
                s.line,
                format!("unknown or invalid column setting {}; ignored", short(key)),
            ),
        }
    }

    fn indexes(&mut self, table: &mut RawTable, line: usize) {
        loop {
            self.skip_newlines();
            let t = self.peek().clone();
            let mut items = Vec::new();
            match t.tok {
                Tok::Eof => {
                    self.warn(line, "`indexes` block is not closed");
                    return;
                }
                Tok::Punct('}') => {
                    self.bump();
                    self.end_line("`}`");
                    return;
                }
                Tok::Punct('(') => {
                    self.bump();
                    loop {
                        self.skip_newlines();
                        let p = self.peek().clone();
                        let item = match p.tok {
                            Tok::Punct(')') => {
                                self.bump();
                                break;
                            }
                            Tok::Punct(',') => {
                                self.bump();
                                continue;
                            }
                            Tok::Ident(s) | Tok::Quoted(s) => IndexItem::Column(s),
                            Tok::Expr(e) => IndexItem::Expression(e),
                            _ => {
                                self.warn(
                                    p.line,
                                    format!(
                                        "unexpected {} in an index; index skipped",
                                        p.describe()
                                    ),
                                );
                                items.clear();
                                break;
                            }
                        };
                        self.bump();
                        let desc = self.sort_order();
                        items.push((item, desc));
                    }
                    if items.is_empty() {
                        self.skip_line();
                        continue;
                    }
                }
                Tok::Ident(s) | Tok::Quoted(s) => {
                    self.bump();
                    items.push((IndexItem::Column(s), false));
                }
                Tok::Expr(e) => {
                    self.bump();
                    items.push((IndexItem::Expression(e), false));
                }
                _ => {
                    self.warn(
                        t.line,
                        format!("unexpected {} in `indexes`; line skipped", t.describe()),
                    );
                    self.skip_line();
                    continue;
                }
            }
            let mut index = RawIndex {
                items,
                pk: false,
                unique: false,
                name: None,
                method: None,
                line: t.line,
            };
            if index.items.len() == 1 && self.sort_order() {
                index.items[0].1 = true;
            }
            if self.at_punct('[') {
                for s in self.settings() {
                    match (s.key.as_str(), s.value) {
                        ("pk", None) => index.pk = true,
                        ("unique", None) => index.unique = true,
                        ("name", Some(Value::Str(n))) => index.name = Some(n),
                        ("type", Some(Value::Words(w))) => index.method = Some(w.to_lowercase()),
                        ("note", Some(Value::Str(_))) => {}
                        (key, _) => self.warn(
                            s.line,
                            format!("unknown or invalid index setting {}; ignored", short(key)),
                        ),
                    }
                }
            }
            self.end_line("the index");
            table.indexes.push(index);
        }
    }

    /// An optional `[desc]` / `[asc]` after an index part. Returns whether
    /// it was `desc`. A bracket holding anything else is left alone.
    fn sort_order(&mut self) -> bool {
        if !self.at_punct('[') {
            return false;
        }
        let word = self.peek_n(1).clone();
        if (word.is_kw("desc") || word.is_kw("asc")) && self.peek_n(2).is_punct(']') {
            self.bump();
            self.bump();
            self.bump();
            return word.is_kw("desc");
        }
        false
    }

    fn checks(&mut self, table: &mut RawTable, line: usize) {
        loop {
            self.skip_newlines();
            let t = self.peek().clone();
            match t.tok {
                Tok::Eof => {
                    self.warn(line, "`checks` block is not closed");
                    return;
                }
                Tok::Punct('}') => {
                    self.bump();
                    self.end_line("`}`");
                    return;
                }
                Tok::Expr(expression) => {
                    self.bump();
                    let mut check = CheckConstraint {
                        name: None,
                        expression,
                    };
                    if self.at_punct('[') {
                        for s in self.settings() {
                            match (s.key.as_str(), s.value) {
                                ("name", Some(Value::Str(n))) => check.name = Some(n),
                                (key, _) => self.warn(
                                    s.line,
                                    format!("unknown check setting {}; ignored", short(key)),
                                ),
                            }
                        }
                    }
                    self.end_line("the check");
                    table.checks.push(check);
                }
                _ => {
                    self.warn(
                        t.line,
                        format!(
                            "expected a `` `check expression` ``, found {}; line skipped",
                            t.describe()
                        ),
                    );
                    self.skip_line();
                }
            }
        }
    }

    fn enum_block(&mut self, line: usize) {
        let Some(path) = self.name_path() else {
            self.warn(line, "expected an enum name; skipped");
            self.skip_unsupported_block();
            return;
        };
        if !self.open_brace("the enum name", line) {
            return;
        }
        let mut values = Vec::new();
        loop {
            self.skip_newlines();
            let t = self.peek().clone();
            match &t.tok {
                Tok::Eof => {
                    self.warn(line, "enum is not closed");
                    break;
                }
                Tok::Punct('}') => {
                    self.bump();
                    self.end_line("`}`");
                    break;
                }
                Tok::Ident(v) | Tok::Quoted(v) | Tok::Str(v) | Tok::Number(v) => {
                    let v = v.clone();
                    self.bump();
                    if self.at_punct('[') {
                        for s in self.settings() {
                            if !(s.key == "note" && matches!(s.value, Some(Value::Str(_)))) {
                                self.warn(
                                    s.line,
                                    format!("unknown enum value setting {}; ignored", s.label()),
                                );
                            }
                        }
                    }
                    self.end_line("the enum value");
                    values.push(v);
                }
                _ => {
                    self.warn(
                        t.line,
                        format!("unexpected {} in an enum; line skipped", t.describe()),
                    );
                    self.skip_line();
                }
            }
        }
        self.file.enums.push(RawEnum { path, values, line });
    }

    fn group(&mut self, line: usize) {
        let Some(name) = self.peek().name().map(str::to_owned) else {
            self.warn(line, "expected a table group name; skipped");
            self.skip_unsupported_block();
            return;
        };
        self.bump();
        let mut group = RawGroup {
            name,
            color: None,
            note: None,
            tables: Vec::new(),
        };
        if self.at_punct('[') {
            for s in self.settings() {
                match (s.key.as_str(), s.value) {
                    ("color", Some(Value::Color(c))) if is_valid_color(&c) => {
                        group.color = Some(c.to_ascii_lowercase())
                    }
                    ("color", _) => self.warn(s.line, "invalid table group color; ignored"),
                    ("note", Some(Value::Str(n))) => group.note = Some(n),
                    (key, _) => self.warn(
                        s.line,
                        format!("unknown table group setting {}; ignored", short(key)),
                    ),
                }
            }
        }
        if !self.open_brace("the table group name", line) {
            return;
        }
        loop {
            self.skip_newlines();
            let t = self.peek().clone();
            match &t.tok {
                Tok::Eof => {
                    self.warn(line, "table group is not closed");
                    break;
                }
                Tok::Punct('}') => {
                    self.bump();
                    self.end_line("`}`");
                    break;
                }
                Tok::Ident(_) if self.at_note() => {
                    self.bump();
                    if let Some(n) = self.note_value(t.line) {
                        group.note = Some(n);
                    }
                }
                Tok::Ident(_) | Tok::Quoted(_) => {
                    if let Some(path) = self.name_path() {
                        group.tables.push((path, t.line));
                    }
                    self.end_line("the table name");
                }
                _ => {
                    self.warn(
                        t.line,
                        format!("unexpected {} in a table group; line skipped", t.describe()),
                    );
                    self.skip_line();
                }
            }
        }
        self.file.groups.push(group);
    }
}

// ---------------------------------------------------------------------------
// Build pass
// ---------------------------------------------------------------------------

struct Resolver {
    dialect: Dialect,
    aliases: BTreeMap<String, QualifiedName>,
}

impl Resolver {
    /// The table `path` names: a real table of that name first, then a
    /// table alias (single-part paths only).
    fn key(&self, path: &[String], schema: &SchemaModel) -> QualifiedName {
        let own = self.own_key(path);
        if let [name] = path
            && !schema.tables.contains_key(&own)
            && let Some(k) = self.aliases.get(name)
        {
            return k.clone();
        }
        own
    }

    /// Like [`Self::key`] but never through an alias.
    fn own_key(&self, path: &[String]) -> QualifiedName {
        match path {
            [schema, name] => QualifiedName::new(schema_for(self.dialect, Some(schema)), name),
            [name] => QualifiedName::new(schema_for(self.dialect, None), name),
            _ => QualifiedName::new(schema_for(self.dialect, None), ""),
        }
    }
}

fn display(path: &[String]) -> String {
    short(&path.join("."))
}

fn build(file: RawFile, dialect: Dialect, sink: &mut Sink) -> DbmlImport {
    let mut resolver = Resolver {
        dialect,
        aliases: BTreeMap::new(),
    };
    let mut schema = SchemaModel::new();
    let mut hints = Hints::default();

    for raw in file.enums {
        let key = resolver.own_key(&raw.path);
        if schema.enums.contains_key(&key) {
            sink.warn(
                raw.line,
                format!("duplicate enum {}; skipped", display(&raw.path)),
            );
            continue;
        }
        schema.insert_enum(EnumType {
            name: key,
            values: raw.values,
        });
    }

    for raw in file.tables {
        let key = resolver.own_key(&raw.path);
        if schema.tables.contains_key(&key) {
            sink.warn(
                raw.line,
                format!("duplicate table {}; skipped", display(&raw.path)),
            );
            continue;
        }
        if let Some(alias) = &raw.alias {
            if resolver.aliases.contains_key(alias) {
                sink.warn(
                    raw.line,
                    format!("duplicate table alias {}; ignored", short(alias)),
                );
            } else {
                resolver.aliases.insert(alias.clone(), key.clone());
            }
        }
        if let Some((color, line)) = &raw.color {
            if is_valid_color(color) {
                hints
                    .table_colors
                    .insert(key.clone(), color.to_ascii_lowercase());
            } else {
                sink.warn(
                    *line,
                    "`headercolor` is not a valid `#rgb` or `#rrggbb` colour; ignored",
                );
            }
        }
        schema.insert_table(build_table(key, raw, dialect, sink));
    }

    for r in file.refs {
        apply_ref(&mut schema, &resolver, r, sink);
    }

    for g in file.groups {
        let mut tables = Vec::new();
        for (path, line) in g.tables {
            let key = resolver.key(&path, &schema);
            if !schema.tables.contains_key(&key) {
                sink.warn(
                    line,
                    format!(
                        "table group {} names unknown table {}; ignored",
                        short(&g.name),
                        display(&path)
                    ),
                );
            } else if !tables.contains(&key) {
                tables.push(key);
            }
        }
        hints.groups.push(GroupHint {
            name: g.name,
            color: g.color,
            note: g.note,
            tables,
        });
    }

    schema.normalize();
    DbmlImport {
        schema,
        project: file.project,
        hints,
        warnings: Vec::new(),
    }
}

fn build_table(key: QualifiedName, raw: RawTable, dialect: Dialect, sink: &mut Sink) -> Table {
    let mut table = Table::new(key.clone());
    table.comment = raw.note;
    let mut seen = BTreeSet::new();
    let mut column_pk = Vec::new();
    let mut explicit_nullable = Vec::new();
    for c in raw.columns {
        if !seen.insert(c.name.clone()) {
            sink.warn(
                c.line,
                format!("duplicate column {}; skipped", short(&c.name)),
            );
            continue;
        }
        if c.pk {
            column_pk.push(c.name.clone());
        }
        if c.unique {
            table.unique_constraints.push(UniqueConstraint {
                name: None,
                columns: vec![c.name.clone()],
            });
        }
        explicit_nullable.push(c.nullable);
        table.columns.push(Column {
            name: c.name,
            data_type: c.data_type,
            nullable: true,
            default: c.default,
            identity: c.increment.then(|| increment_identity(dialect)),
            generated: None,
            comment: c.note,
        });
    }

    let mut used_names: BTreeSet<String> = BTreeSet::new();
    for index in raw.indexes {
        let mut missing = None;
        let mut columns = Vec::new();
        let mut parts = Vec::new();
        for (item, desc) in &index.items {
            let mut text = match item {
                IndexItem::Column(c) => {
                    if !seen.contains(c) {
                        missing = Some(c.clone());
                    }
                    parts.push(IndexPart::Column(c));
                    c.clone()
                }
                IndexItem::Expression(e) => {
                    parts.push(IndexPart::Expression);
                    e.clone()
                }
            };
            if *desc {
                text.push_str(DESC_SUFFIX);
            }
            columns.push(text);
        }
        if let Some(c) = missing {
            sink.warn(
                index.line,
                format!("index names unknown column {}; skipped", short(&c)),
            );
            continue;
        }
        if index.pk {
            if table.primary_key.is_some() {
                sink.warn(index.line, "second primary key; ignored");
                continue;
            }
            if index
                .items
                .iter()
                .any(|(i, d)| *d || matches!(i, IndexItem::Expression(_)))
            {
                sink.warn(
                    index.line,
                    "a primary key cannot hold expressions or descending columns; ignored",
                );
                continue;
            }
            table.primary_key = Some(PrimaryKey {
                name: index.name,
                columns,
            });
            continue;
        }
        let name = match index.name {
            Some(n) => n,
            None => {
                let base = default_index_name(&key.name, &parts);
                let mut name = base.clone();
                let mut n = 1;
                while used_names.contains(&name) {
                    name = format!("{base}{n}");
                    n += 1;
                }
                name
            }
        };
        used_names.insert(name.clone());
        table.indexes.push(Index {
            name,
            columns,
            unique: index.unique,
            method: index.method,
            predicate: None,
        });
    }

    if !column_pk.is_empty() {
        if table.primary_key.is_some() {
            sink.warn(
                raw.line,
                "primary key given both on columns and in `indexes`; the index wins",
            );
        } else {
            table.primary_key = Some(PrimaryKey {
                name: None,
                columns: column_pk,
            });
        }
    }

    // Primary key columns are NOT NULL unless written `null`.
    for (col, explicit) in table.columns.iter_mut().zip(explicit_nullable) {
        let in_pk = table
            .primary_key
            .as_ref()
            .is_some_and(|pk| pk.columns.contains(&col.name));
        col.nullable = explicit.unwrap_or(!in_pk);
    }

    table.check_constraints = raw.checks;
    table
}

fn apply_ref(schema: &mut SchemaModel, resolver: &Resolver, r: RawRef, sink: &mut Sink) {
    let (holder, target) = match r.op {
        RefOp::ManyToOne => (&r.left, &r.right),
        RefOp::OneToMany | RefOp::OneToOne => (&r.right, &r.left),
        RefOp::ManyToMany => {
            sink.warn(
                r.line,
                "many-to-many (`<>`) relationships have no foreign key; skipped (use a junction table)",
            );
            return;
        }
    };
    let holder_key = resolver.key(&holder.table, schema);
    let target_key = resolver.key(&target.table, schema);
    for (key, end) in [(&holder_key, holder), (&target_key, target)] {
        let Some(table) = schema.tables.get(key) else {
            sink.warn(
                r.line,
                format!(
                    "relationship names unknown table {}; skipped",
                    display(&end.table)
                ),
            );
            return;
        };
        if let Some(c) = end.columns.iter().find(|c| table.column(c).is_none()) {
            sink.warn(
                r.line,
                format!(
                    "relationship names unknown column {} of {}; skipped",
                    short(c),
                    display(&end.table)
                ),
            );
            return;
        }
    }
    if holder.columns.len() != target.columns.len() {
        sink.warn(
            r.line,
            "relationship endpoints have different column counts; skipped",
        );
        return;
    }
    let fk = ForeignKey {
        name: r.name,
        columns: holder.columns.clone(),
        referenced_table: target_key,
        referenced_columns: target.columns.clone(),
        on_delete: r.on_delete,
        on_update: r.on_update,
    };
    if let Some(t) = schema.tables.get_mut(&holder_key) {
        t.foreign_keys.push(fk);
    }
}
