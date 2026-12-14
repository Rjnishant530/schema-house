//! Splits a SQL script into statements without parsing it.
//!
//! Why a hand-written splitter instead of letting `sqlparser` walk the whole
//! script: a single unparsable statement (a procedure body, a vendor
//! extension) must become one warning while everything around it still
//! imports. Parsing chunk by chunk gives exactly that, and a lexical splitter
//! never fails: the worst it can do is hand the parser a chunk the parser then
//! rejects.
//!
//! The splitter knows just enough lexical structure to find top-level
//! statement terminators:
//! - `'...'` strings (doubled-quote escapes; backslash escapes for MySQL /
//!   MariaDB and PostgreSQL `E'...'`), `"..."` identifiers, `` `...` ``
//!   (MySQL, MariaDB, SQLite, ClickHouse), `[...]` (SQL Server, SQLite);
//! - `--` line comments, `#` line comments (MySQL / MariaDB), `/* */` block
//!   comments (nesting for PostgreSQL / CockroachDB); MySQL `/*! ... */`
//!   conditional comments are treated as statement content, as mysqldump
//!   relies on them;
//! - PostgreSQL / CockroachDB dollar quoting (`$$ ... $$`, `$tag$ ... $tag$`);
//! - the MySQL client `DELIMITER xx` command, the SQL Server `GO` batch
//!   separator line and the Oracle SQL*Plus `/` line;
//! - `BEGIN ... END` / `CASE ... END` nesting inside `CREATE ... TRIGGER |
//!   FUNCTION | PROCEDURE | EVENT | PACKAGE` statements (SQLite triggers,
//!   SQL Server procedures, MySQL bodies without `DELIMITER`) and SQL Server
//!   `IF` / `WHILE` / `BEGIN` batches. Oracle routines and anonymous blocks end
//!   only at a `/` line (or the end of input), as in SQL*Plus.
//!
//! It also records each chunk's maximum parenthesis depth so absurdly nested
//! input can be refused before it reaches the recursive-descent parser.

use sh_model::Dialect;

/// One statement's text as it appears in the script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawStatement<'a> {
    /// From the first significant character to just before the terminator.
    pub text: &'a str,
    /// 1-based line of the first significant character.
    pub line: usize,
    /// 1-based column (in characters) of the first significant character.
    pub column: usize,
    /// Deepest parenthesis nesting seen outside strings and comments.
    pub max_depth: usize,
}

/// Words that open a routine whose body may contain `;`.
const ROUTINE_WORDS: &[&str] = &[
    "TRIGGER",
    "PROCEDURE",
    "PROC",
    "FUNCTION",
    "PACKAGE",
    "EVENT",
];
/// Words that show a `CREATE` / `ALTER` is about something other than a
/// routine (so `CREATE TABLE function (...)` is not mistaken for one).
const NON_ROUTINE_WORDS: &[&str] = &[
    "TABLE",
    "VIEW",
    "INDEX",
    "SEQUENCE",
    "SCHEMA",
    "DATABASE",
    "DOMAIN",
    "EXTENSION",
    "POLICY",
    "RULE",
    "ROLE",
    "USER",
];

#[derive(Default)]
struct Current {
    /// `(byte offset, line, column)` of the first significant character.
    first: Option<(usize, usize, usize)>,
    depth: usize,
    max_depth: usize,
    /// Number of words seen so far (only the first few matter).
    words: usize,
    create_or_alter: bool,
    /// Routine classification decided (either way).
    decided: bool,
    routine: bool,
    /// Whether `BEGIN` / `CASE` / `END` are counted.
    counting: bool,
    block: usize,
    /// The last counted word was an `END` directly followed by `CASE`: that
    /// `CASE` closes the CASE statement the `END` already counted, it does
    /// not open a new block.
    end_case: bool,
}

struct Splitter<'a> {
    src: &'a str,
    b: &'a [u8],
    dialect: Dialect,
    i: usize,
    line: usize,
    line_start: usize,
    cur: Current,
    /// Custom terminator set by `DELIMITER`; `None` means `;`.
    delimiter: Option<Vec<u8>>,
    /// A `COPY ... FROM stdin` was just flushed: its data lines follow.
    copy_data: bool,
    out: Vec<RawStatement<'a>>,
}

pub(crate) fn split(sql: &str, dialect: Dialect) -> Vec<RawStatement<'_>> {
    let mut s = Splitter {
        src: sql,
        b: sql.as_bytes(),
        dialect,
        i: 0,
        line: 1,
        line_start: 0,
        cur: Current::default(),
        delimiter: None,
        copy_data: false,
        out: Vec::new(),
    };
    s.run();
    s.out
}

fn is_ident_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}

impl<'a> Splitter<'a> {
    fn mysql(&self) -> bool {
        self.dialect.is_mysql_family()
    }

    fn pg(&self) -> bool {
        self.dialect.is_postgres_family()
    }

    fn run(&mut self) {
        let n = self.b.len();
        let mut at_line_start = true;
        while self.i < n {
            let c = self.b[self.i];
            if c == b'\n' {
                self.newline_at(self.i);
                self.i += 1;
                at_line_start = true;
                if self.copy_data {
                    self.skip_copy_data();
                }
                continue;
            }
            if c.is_ascii_whitespace() {
                self.i += 1;
                continue;
            }
            if at_line_start {
                at_line_start = false;
                if self.line_command() {
                    continue;
                }
            }
            if let Some(len) = self.delimiter.as_ref().map(Vec::len) {
                if self.at_delimiter() {
                    let end = self.i;
                    self.i += len;
                    self.flush(end);
                    continue;
                }
            } else if c == b';'
                && self.cur.block == 0
                && !(self.dialect == Dialect::Oracle && self.cur.routine)
            {
                let end = self.i;
                self.i += 1;
                self.flush(end);
                continue;
            }
            self.token(c);
        }
        self.flush(n);
    }

    /// Handles a line-level client command at the first significant byte of
    /// a line. Returns `true` when the line was consumed.
    fn line_command(&mut self) -> bool {
        let rest_end = self.b[self.i..]
            .iter()
            .position(|&c| c == b'\n')
            .map_or(self.b.len(), |p| self.i + p);
        let rest = self.src[self.i..rest_end].trim_end();
        let upper_starts = |kw: &str| {
            rest.len() >= kw.len()
                && rest.as_bytes()[..kw.len()].eq_ignore_ascii_case(kw.as_bytes())
        };
        if self.mysql()
            && self.cur.first.is_none()
            && upper_starts("DELIMITER")
            && rest
                .as_bytes()
                .get(9)
                .is_some_and(|c| *c == b' ' || *c == b'\t')
        {
            let d = rest[9..].trim();
            if !d.is_empty() {
                self.delimiter = if d == ";" {
                    None
                } else {
                    Some(d.as_bytes().to_vec())
                };
            }
            self.i = rest_end;
            return true;
        }
        if self.pg() && self.cur.first.is_none() && rest.starts_with('\\') {
            // psql meta-command (`\connect`, `\restrict`, ...): one line.
            self.i = rest_end;
            return true;
        }
        if self.dialect == Dialect::SqlServer && is_go_line(rest) {
            let end = self.i;
            self.i = rest_end;
            self.flush(end);
            return true;
        }
        if self.dialect == Dialect::Oracle && rest == "/" {
            let end = self.i;
            self.i = rest_end;
            self.flush(end);
            return true;
        }
        false
    }

    /// Skips the data lines of `COPY ... FROM stdin`, through the `\.` line.
    fn skip_copy_data(&mut self) {
        self.copy_data = false;
        while self.i < self.b.len() {
            let eol = self.b[self.i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(self.b.len(), |p| self.i + p);
            let line = self.src[self.i..eol].trim();
            if eol < self.b.len() {
                self.newline_at(eol);
            }
            self.i = (eol + 1).min(self.b.len());
            if line == "\\." {
                return;
            }
        }
    }

    fn at_delimiter(&self) -> bool {
        self.delimiter
            .as_ref()
            .is_some_and(|d| self.b[self.i..].starts_with(d))
    }

    fn newline_at(&mut self, i: usize) {
        self.line += 1;
        self.line_start = i + 1;
    }

    fn mark(&mut self) {
        if self.cur.first.is_none() {
            let column = self.src[self.line_start..self.i].chars().count() + 1;
            self.cur.first = Some((self.i, self.line, column));
        }
    }

    fn flush(&mut self, end: usize) {
        let cur = std::mem::take(&mut self.cur);
        if let Some((start, line, column)) = cur.first {
            let text = self.src[start..end].trim_end();
            if !text.is_empty() {
                self.copy_data = self.pg() && is_copy_from_stdin(text);
                self.out.push(RawStatement {
                    text,
                    line,
                    column,
                    max_depth: cur.max_depth,
                });
            }
        }
    }

    fn token(&mut self, c: u8) {
        let next = self.b.get(self.i + 1).copied();
        match c {
            b'-' if next == Some(b'-') => self.skip_line_comment(),
            b'#' if self.mysql() => self.skip_line_comment(),
            b'/' if next == Some(b'*') => {
                if self.mysql() && self.b.get(self.i + 2) == Some(&b'!') {
                    self.mark();
                }
                self.skip_block_comment();
            }
            b'\'' => {
                self.mark();
                let backslash = self.mysql() || (self.pg() && self.e_string_prefix());
                self.skip_quoted(b'\'', backslash);
            }
            b'"' => {
                self.mark();
                let backslash = self.mysql();
                self.skip_quoted(b'"', backslash);
            }
            b'`' if matches!(
                self.dialect,
                Dialect::MySql | Dialect::MariaDb | Dialect::Sqlite | Dialect::ClickHouse
            ) =>
            {
                self.mark();
                self.skip_quoted(b'`', false);
            }
            b'[' if matches!(self.dialect, Dialect::SqlServer | Dialect::Sqlite) => {
                self.mark();
                self.skip_quoted(b']', false);
            }
            b'$' if self.pg() && (self.i == 0 || !is_ident_byte(self.b[self.i - 1])) => {
                self.mark();
                if !self.skip_dollar_quoted() {
                    self.i += 1;
                }
            }
            b'(' => {
                self.mark();
                self.cur.depth += 1;
                self.cur.max_depth = self.cur.max_depth.max(self.cur.depth);
                self.i += 1;
            }
            b')' => {
                self.mark();
                self.cur.depth = self.cur.depth.saturating_sub(1);
                self.i += 1;
            }
            c if is_ident_start(c) => {
                self.mark();
                let start = self.i;
                while self.i < self.b.len() && is_ident_byte(self.b[self.i]) && !self.at_delimiter()
                {
                    self.i += 1;
                }
                let word = &self.src[start..self.i];
                self.word(word);
            }
            _ => {
                self.mark();
                self.i += 1;
            }
        }
    }

    /// Whether the `'` at `self.i` opens a PostgreSQL `E'...'` string.
    fn e_string_prefix(&self) -> bool {
        let i = self.i;
        i >= 1 && matches!(self.b[i - 1], b'E' | b'e') && (i < 2 || !is_ident_byte(self.b[i - 2]))
    }

    fn word(&mut self, word: &str) {
        let needed = self.cur.words < 8 || self.cur.counting;
        let upper = if needed && word.len() <= 16 {
            word.to_ascii_uppercase()
        } else {
            String::new()
        };
        self.cur.words += 1;
        if self.cur.words == 1 {
            self.cur.create_or_alter = upper == "CREATE" || upper == "ALTER";
            match self.dialect {
                Dialect::Oracle if upper == "BEGIN" || upper == "DECLARE" => {
                    self.cur.routine = true;
                    self.cur.decided = true;
                }
                Dialect::SqlServer if matches!(upper.as_str(), "IF" | "WHILE") => {
                    self.cur.counting = true;
                }
                Dialect::SqlServer if upper == "BEGIN" => {
                    self.cur.counting = !self.next_word_is(&["TRAN", "TRANSACTION", "DISTRIBUTED"]);
                }
                _ => {}
            }
        } else if self.cur.create_or_alter && !self.cur.decided && self.cur.words <= 8 {
            if ROUTINE_WORDS.contains(&upper.as_str())
                || (self.dialect == Dialect::Oracle && upper == "TYPE")
            {
                self.cur.routine = true;
                self.cur.decided = true;
                self.cur.counting = self.dialect != Dialect::Oracle;
            } else if NON_ROUTINE_WORDS.contains(&upper.as_str()) || upper == "TYPE" {
                self.cur.decided = true;
            }
        }
        if !self.cur.counting {
            return;
        }
        match upper.as_str() {
            "BEGIN" => {
                if !self.next_word_is(&["TRAN", "TRANSACTION", "DISTRIBUTED", "WORK"]) {
                    self.cur.block += 1;
                }
            }
            // `END CASE`: the END already closed this CASE.
            "CASE" if self.cur.end_case => self.cur.end_case = false,
            "CASE" => self.cur.block += 1,
            "END"
                if self.cur.block > 0
                    && !self.next_word_is(&["IF", "LOOP", "WHILE", "REPEAT", "FOR"]) =>
            {
                self.cur.block -= 1;
                self.cur.end_case = self.next_word_is(&["CASE"]);
            }
            _ => {}
        }
    }

    /// Whether the next word after `self.i` (skipping spaces) is one of
    /// `words` (case-insensitive).
    fn next_word_is(&self, words: &[&str]) -> bool {
        let mut j = self.i;
        while j < self.b.len() && self.b[j].is_ascii_whitespace() {
            j += 1;
        }
        let start = j;
        while j < self.b.len() && is_ident_byte(self.b[j]) {
            j += 1;
        }
        let next = &self.b[start..j];
        words
            .iter()
            .any(|w| next.eq_ignore_ascii_case(w.as_bytes()))
    }

    fn skip_line_comment(&mut self) {
        while self.i < self.b.len() && self.b[self.i] != b'\n' {
            self.i += 1;
        }
    }

    fn skip_block_comment(&mut self) {
        let nesting = self.pg();
        let mut depth = 0usize;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            let next = self.b.get(self.i + 1).copied();
            if c == b'/' && next == Some(b'*') {
                if depth == 0 || nesting {
                    depth += 1;
                }
                self.i += 2;
            } else if c == b'*' && next == Some(b'/') {
                self.i += 2;
                depth -= 1;
                if depth == 0 {
                    return;
                }
            } else {
                if c == b'\n' {
                    self.newline_at(self.i);
                }
                self.i += 1;
            }
        }
    }

    /// Skips a quoted region opened at `self.i`. A doubled `close` is an
    /// escaped quote; `backslash` makes `\x` an escape too. Unterminated
    /// regions run to the end of input.
    fn skip_quoted(&mut self, close: u8, backslash: bool) {
        self.i += 1;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c == b'\n' {
                self.newline_at(self.i);
            }
            if backslash && c == b'\\' {
                if self.b.get(self.i + 1) == Some(&b'\n') {
                    self.newline_at(self.i + 1);
                }
                self.i += 2;
                continue;
            }
            self.i += 1;
            if c == close {
                if self.b.get(self.i) == Some(&close) {
                    self.i += 1;
                    continue;
                }
                return;
            }
        }
        self.i = self.b.len();
    }

    /// Skips a PostgreSQL dollar-quoted string at `self.i`. Returns `false`
    /// (consuming nothing) when the `$` does not open one (e.g. `$1`).
    fn skip_dollar_quoted(&mut self) -> bool {
        let b = self.b;
        let mut j = self.i + 1;
        if j < b.len() && is_ident_start(b[j]) {
            while j < b.len() && is_ident_byte(b[j]) && b[j] != b'$' {
                j += 1;
            }
        }
        if b.get(j) != Some(&b'$') {
            return false;
        }
        let tag = &b[self.i..=j];
        let body_start = j + 1;
        let end = b[body_start..]
            .windows(tag.len())
            .position(|w| w == tag)
            .map_or(b.len(), |p| body_start + p + tag.len());
        for (k, &c) in b.iter().enumerate().take(end).skip(self.i) {
            if c == b'\n' {
                self.newline_at(k);
            }
        }
        self.i = end;
        true
    }
}

/// `COPY ... FROM stdin` (psql reads the data that follows from the script).
fn is_copy_from_stdin(text: &str) -> bool {
    if !text
        .get(..4)
        .is_some_and(|w| w.eq_ignore_ascii_case("COPY"))
    {
        return false;
    }
    let words: Vec<&str> = text.split_ascii_whitespace().collect();
    words
        .windows(2)
        .any(|w| w[0].eq_ignore_ascii_case("FROM") && w[1].eq_ignore_ascii_case("STDIN"))
}

/// `GO` or `GO <count>` on its own line (SQL Server batch separator).
fn is_go_line(rest: &str) -> bool {
    let mut parts = rest.split_ascii_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    if !first.eq_ignore_ascii_case("GO") {
        return false;
    }
    match (parts.next(), parts.next()) {
        (None, _) => true,
        (Some(n), None) => n.bytes().all(|c| c.is_ascii_digit()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(sql: &str, d: Dialect) -> Vec<&str> {
        split(sql, d).into_iter().map(|s| s.text).collect()
    }

    #[test]
    fn splits_on_semicolons_outside_quotes_and_comments() {
        let sql =
            "create table a (x text default ';'); -- c;\n/* ; */ create table \"b;\" (y int);";
        assert_eq!(
            texts(sql, Dialect::PostgreSql),
            vec![
                "create table a (x text default ';')",
                "create table \"b;\" (y int)"
            ]
        );
    }

    #[test]
    fn tracks_lines_and_columns() {
        let sql = "\n\n  select 1;\n-- x\nselect\n2";
        let s = split(sql, Dialect::PostgreSql);
        assert_eq!((s[0].line, s[0].column), (3, 3));
        assert_eq!((s[1].line, s[1].column), (5, 1));
        assert_eq!(s[1].text, "select\n2");
    }

    #[test]
    fn dollar_quotes_keep_function_bodies_whole() {
        let sql = "create function f() returns int as $body$ begin; return 1; end $body$ language plpgsql;\nselect $1;";
        let s = texts(sql, Dialect::PostgreSql);
        assert_eq!(s.len(), 2);
        assert!(s[0].ends_with("language plpgsql"));
    }

    #[test]
    fn mysql_delimiter_and_backslash_escapes() {
        let sql = "insert into t values ('it\\'s;');\nDELIMITER $$\ncreate procedure p() begin select 1; select 2; end$$\nDELIMITER ;\ncreate table x (id int);";
        let s = texts(sql, Dialect::MySql);
        assert_eq!(s.len(), 3);
        assert!(s[1].starts_with("create procedure p()"));
        assert!(s[1].ends_with("end"));
        assert_eq!(s[2], "create table x (id int)");
    }

    #[test]
    fn sqlite_trigger_bodies_are_kept_whole() {
        let sql = "create trigger t after insert on a begin update b set x = case when 1 then 2 end; delete from c; end;\ncreate table d (id int);";
        let s = texts(sql, Dialect::Sqlite);
        assert_eq!(s.len(), 2);
        assert!(s[0].ends_with("end"));
    }

    #[test]
    fn end_case_closes_the_case_block() {
        // MySQL routine sent without DELIMITER (dbmate style): `END CASE`
        // closes the CASE statement, it does not open a new block.
        let sql = "create procedure p(x int) begin case x when 1 then select 1; else select 2; end case; end;\ncreate table t (id int);";
        let s = texts(sql, Dialect::MySql);
        assert_eq!(s.len(), 2, "{s:?}");
        assert!(s[0].ends_with("end case; end"));
        assert_eq!(s[1], "create table t (id int)");
        // Same shape with a nested CASE expression and an `END CASE` in caps.
        let sql = "CREATE PROCEDURE q() BEGIN CASE WHEN 1 THEN SET @a = CASE WHEN 2 THEN 3 END; END CASE; END;\nCREATE TABLE u (id int);";
        assert_eq!(texts(sql, Dialect::MariaDb).len(), 2);
        // `END, CASE`: two CASE expressions side by side still balance.
        let sql = "create procedure r() begin select case when 1 then 2 end, case when 3 then 4 end; end;\ncreate table v (id int);";
        assert_eq!(texts(sql, Dialect::MySql).len(), 2);
    }

    #[test]
    fn table_named_like_a_routine_keyword_is_not_a_routine() {
        let sql = "create table function (a int, b int); create table c (d int);";
        assert_eq!(texts(sql, Dialect::MySql).len(), 2);
    }

    #[test]
    fn sql_server_go_and_oracle_slash() {
        let s = texts(
            "create table a (x int)\nGO\ncreate table b (y int)\ngo 2\n",
            Dialect::SqlServer,
        );
        assert_eq!(s, vec!["create table a (x int)", "create table b (y int)"]);
        let s = texts(
            "create or replace procedure p is begin null; end;\n/\ncreate table t (x int);",
            Dialect::Oracle,
        );
        assert_eq!(s.len(), 2);
        assert!(s[0].ends_with("end;"));
    }

    #[test]
    fn comment_only_input_yields_nothing() {
        assert!(split("-- nothing\n/* here */ ;; \n", Dialect::PostgreSql).is_empty());
        assert!(split("", Dialect::MySql).is_empty());
    }

    #[test]
    fn mysql_conditional_comments_are_content() {
        let s = texts("/*!40101 SET NAMES utf8 */;\n/* plain */;", Dialect::MySql);
        assert_eq!(s, vec!["/*!40101 SET NAMES utf8 */"]);
    }

    #[test]
    fn psql_meta_commands_and_copy_data_are_skipped() {
        let sql = "\\restrict abc\nCOPY t (a, b) FROM stdin;\n1\tx;y\n2\t'\n\\.\nCREATE TABLE u (id int);\n\\unrestrict abc\n";
        let s = split(sql, Dialect::PostgreSql);
        let texts: Vec<&str> = s.iter().map(|s| s.text).collect();
        assert_eq!(
            texts,
            vec!["COPY t (a, b) FROM stdin", "CREATE TABLE u (id int)"]
        );
        assert_eq!(s[1].line, 6);
    }

    #[test]
    fn records_parenthesis_depth() {
        let s = split("select ((((1))));", Dialect::PostgreSql);
        assert_eq!(s[0].max_depth, 4);
    }

    #[test]
    fn unterminated_regions_do_not_panic() {
        for sql in [
            "select 'abc",
            "select \"abc",
            "select $$abc",
            "/* abc",
            "select `a",
            "[",
        ] {
            for d in Dialect::ALL {
                let _ = split(sql, d);
            }
        }
    }
}
