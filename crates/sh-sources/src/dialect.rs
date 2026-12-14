//! Dialect inference (R6).
//!
//! Evidence comes from two places: adapter hints read from project files
//! ([`crate::adapter::MigrationAdapter::dialect_hints`]) and markers in the
//! migration SQL ([`scan_sql`]). Each dialect gets a score; the result is a
//! ranked list plus a verdict. When the evidence is weak or conflicting the
//! verdict is [`DialectOutcome::Ambiguous`] and the caller must ask the
//! developer (and store the answer in `schemahouse.toml`).
//!
//! The SQL scan first blanks out comments, string literals and quoted
//! identifiers, so a keyword inside a comment or a string never counts.

use std::collections::BTreeMap;

use sh_model::Dialect;

use crate::adapter::{DialectHint, HintOrigin, MigrationUnit};

/// Minimum [`DialectOutcome::Decided`] confidence; below it the caller asks.
pub const DECIDE_THRESHOLD: u8 = 20;

/// Confidence at or above which an inference counts as "high".
pub const HIGH_CONFIDENCE: u8 = 60;

/// SQL markers alone add at most this much to one dialect's score, so a
/// definitive project setting always outweighs keyword counting.
pub const SQL_EVIDENCE_CAP: u32 = 100;

/// A marker contributes `weight * min(occurrences, MARKER_REPEAT_CAP)`.
const MARKER_REPEAT_CAP: usize = 2;

/// A runner-up whose score is more than a third of the leader's makes the
/// evidence conflicting.
const CONFLICT_DIVISOR: u32 = 3;

/// One SQL marker: a fixed label, the dialect it indicates and its weight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Marker {
    pub label: &'static str,
    pub dialect: Dialect,
    pub weight: u32,
}

macro_rules! markers {
    ($($name:ident = $label:literal, $dialect:ident, $weight:literal;)*) => {
        $(const $name: Marker = Marker { label: $label, dialect: Dialect::$dialect, weight: $weight };)*
        /// Every SQL marker [`scan_sql`] recognizes.
        pub const MARKERS: &[Marker] = &[$($name),*];
    };
}

markers! {
    PG_SERIAL = "SERIAL", PostgreSql, 10;
    PG_CAST = "::", PostgreSql, 10;
    PG_DOLLAR = "$$", PostgreSql, 20;
    PG_JSONB = "JSONB", PostgreSql, 20;
    PG_TIMESTAMPTZ = "TIMESTAMPTZ", PostgreSql, 20;
    PG_BYTEA = "BYTEA", PostgreSql, 15;
    PG_EXTENSION = "CREATE EXTENSION", PostgreSql, 20;
    MY_BACKTICK = "`", MySql, 10;
    MY_AUTO_INCREMENT = "AUTO_INCREMENT", MySql, 20;
    MY_ENGINE = "ENGINE=", MySql, 20;
    MY_EXEC_COMMENT = "/*!", MySql, 20;
    MY_UNSIGNED = "UNSIGNED", MySql, 5;
    LITE_AUTOINCREMENT = "AUTOINCREMENT", Sqlite, 20;
    LITE_WITHOUT_ROWID = "WITHOUT ROWID", Sqlite, 25;
    LITE_PRAGMA = "PRAGMA", Sqlite, 15;
    CH_MERGETREE = "MergeTree", ClickHouse, 40;
    CH_LOWCARDINALITY = "LowCardinality", ClickHouse, 25;
    CH_UINT = "UInt8..UInt256", ClickHouse, 15;
    CH_DATETIME64 = "DateTime64", ClickHouse, 15;
    MS_IDENTITY = "IDENTITY(", SqlServer, 20;
    MS_NVARCHAR = "NVARCHAR", SqlServer, 10;
    MS_GO = "GO", SqlServer, 20;
    MS_UNIQUEIDENTIFIER = "UNIQUEIDENTIFIER", SqlServer, 15;
    MS_DATETIME2 = "DATETIME2", SqlServer, 10;
    MS_DBO = "[dbo]", SqlServer, 15;
    ORA_VARCHAR2 = "VARCHAR2", Oracle, 25;
}

/// ClickHouse engines that `ENGINE = ...` may name; those are not MySQL.
const CLICKHOUSE_ENGINES: &[&str] = &[
    "LOG",
    "TINYLOG",
    "STRIPELOG",
    "DISTRIBUTED",
    "KAFKA",
    "BUFFER",
    "DICTIONARY",
];

/// Occurrences of each marker (keyed by label) in some SQL text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkerCounts {
    counts: BTreeMap<&'static str, (Marker, usize)>,
}

impl MarkerCounts {
    fn add(&mut self, marker: Marker) {
        self.counts.entry(marker.label).or_insert((marker, 0)).1 += 1;
    }

    /// Occurrences of the marker with this label.
    pub fn get(&self, label: &str) -> usize {
        self.counts.get(label).map_or(0, |(_, n)| *n)
    }

    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
    }

    /// One hint per marker seen, weighted by its (capped) occurrences.
    pub fn to_hints(&self) -> Vec<DialectHint> {
        self.counts
            .values()
            .map(|(marker, n)| DialectHint {
                dialect: marker.dialect,
                weight: marker.weight * (*n).min(MARKER_REPEAT_CAP) as u32,
                origin: HintOrigin::SqlMarker {
                    marker: marker.label,
                    occurrences: *n,
                },
            })
            .collect()
    }
}

/// Counts dialect markers in `sql`, adding to `counts`. Comments, string
/// literals and double-quoted identifiers are skipped.
pub fn scan_sql(sql: &str, counts: &mut MarkerCounts) {
    let code = blank_non_code(sql.as_bytes(), counts);
    scan_code(&code, counts);
}

/// Score of one dialect in an inference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialectScore {
    pub dialect: Dialect,
    pub score: u32,
}

/// The verdict of [`infer_dialect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialectOutcome {
    /// One dialect clearly wins. `confidence` is 0-100 and at least
    /// [`DECIDE_THRESHOLD`].
    Decided { dialect: Dialect, confidence: u8 },
    /// The caller must ask. `candidates` are the dialects the evidence points
    /// to, best first; empty means there was no evidence at all (ask from
    /// every dialect).
    Ambiguous { candidates: Vec<Dialect> },
}

/// Ranked dialect inference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialectInference {
    pub outcome: DialectOutcome,
    /// Every dialect with a positive score, best first (ties in
    /// [`Dialect::ALL`] order).
    pub ranked: Vec<DialectScore>,
    /// All evidence considered: the adapter hints, then one hint per SQL
    /// marker seen.
    pub evidence: Vec<DialectHint>,
}

impl DialectInference {
    /// The decided dialect, if any.
    pub fn dialect(&self) -> Option<Dialect> {
        match self.outcome {
            DialectOutcome::Decided { dialect, .. } => Some(dialect),
            DialectOutcome::Ambiguous { .. } => None,
        }
    }

    /// Confidence 0-100 (0 when ambiguous).
    pub fn confidence(&self) -> u8 {
        match self.outcome {
            DialectOutcome::Decided { confidence, .. } => confidence,
            DialectOutcome::Ambiguous { .. } => 0,
        }
    }
}

/// Infers the dialect from adapter hints and migration units' SQL.
pub fn infer_from_units(hints: &[DialectHint], units: &[MigrationUnit]) -> DialectInference {
    infer_dialect(hints, units.iter().map(|u| u.up_sql.as_str()))
}

/// Infers the dialect from adapter hints and SQL texts.
///
/// Scoring: adapter hints add their weight; SQL markers add
/// `weight * min(occurrences, 2)`, capped at [`SQL_EVIDENCE_CAP`] per
/// dialect. When any adapter hint names MariaDB, all MySQL evidence (hints
/// and markers) is credited to MariaDB, and likewise PostgreSQL to
/// CockroachDB: a `mysql://` scheme or MySQL syntax is family-level evidence,
/// and the specific hint (a `mariadb:*` compose image) is the tie-breaker.
///
/// Verdict: with leader score `top`, runner-up `second` and total `sum`,
/// confidence = `min(top, 100) * top / sum`. Decided when confidence is at
/// least [`DECIDE_THRESHOLD`] and no runner-up scores more than a third of
/// the leader; otherwise ambiguous, listing the leader and every such
/// runner-up.
pub fn infer_dialect<'a>(
    hints: &[DialectHint],
    sql: impl IntoIterator<Item = &'a str>,
) -> DialectInference {
    let mut counts = MarkerCounts::default();
    for text in sql {
        scan_sql(text, &mut counts);
    }
    let sql_hints = counts.to_hints();

    let mut adapter_score: BTreeMap<Dialect, u32> = BTreeMap::new();
    for hint in hints {
        let target = family_target(hint.dialect, hints);
        *adapter_score.entry(target).or_default() += hint.weight;
    }
    let mut sql_score: BTreeMap<Dialect, u32> = BTreeMap::new();
    for hint in &sql_hints {
        let target = family_target(hint.dialect, hints);
        *sql_score.entry(target).or_default() += hint.weight;
    }

    let mut ranked: Vec<DialectScore> = Dialect::ALL
        .into_iter()
        .map(|dialect| DialectScore {
            dialect,
            score: adapter_score.get(&dialect).copied().unwrap_or(0)
                + sql_score
                    .get(&dialect)
                    .copied()
                    .unwrap_or(0)
                    .min(SQL_EVIDENCE_CAP),
        })
        .filter(|s| s.score > 0)
        .collect();
    // Stable sort keeps Dialect::ALL order among equal scores.
    ranked.sort_by_key(|s| std::cmp::Reverse(s.score));

    let outcome = verdict(&ranked);
    let mut evidence = hints.to_vec();
    evidence.extend(sql_hints);
    DialectInference {
        outcome,
        ranked,
        evidence,
    }
}

fn verdict(ranked: &[DialectScore]) -> DialectOutcome {
    let Some(top) = ranked.first() else {
        return DialectOutcome::Ambiguous {
            candidates: Vec::new(),
        };
    };
    let total: u64 = ranked.iter().map(|s| u64::from(s.score)).sum();
    let top_score = u64::from(top.score);
    let confidence = (top_score.min(100) * top_score / total.max(1)) as u8;
    let rivals: Vec<Dialect> = ranked[1..]
        .iter()
        .filter(|s| s.score * CONFLICT_DIVISOR > top.score)
        .map(|s| s.dialect)
        .collect();
    if confidence >= DECIDE_THRESHOLD && rivals.is_empty() {
        DialectOutcome::Decided {
            dialect: top.dialect,
            confidence,
        }
    } else {
        let mut candidates = vec![top.dialect];
        candidates.extend(rivals);
        DialectOutcome::Ambiguous { candidates }
    }
}

/// Credits MySQL-family evidence to MariaDB, and PostgreSQL-family evidence
/// to CockroachDB, when a hint names the specific dialect.
fn family_target(dialect: Dialect, hints: &[DialectHint]) -> Dialect {
    let named = |d: Dialect| hints.iter().any(|h| h.dialect == d);
    match dialect {
        Dialect::MySql if named(Dialect::MariaDb) => Dialect::MariaDb,
        Dialect::PostgreSql if named(Dialect::CockroachDb) => Dialect::CockroachDb,
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Lexing

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Copies `sql` with comments, string literals, quoted identifiers and
/// dollar-quoted bodies replaced by spaces (newlines kept) and ASCII
/// uppercased. Records the lexical markers (backtick identifiers, dollar
/// quoting, MySQL `/*!` executable comments) on the way.
fn blank_non_code(sql: &[u8], counts: &mut MarkerCounts) -> Vec<u8> {
    let mut out = Vec::with_capacity(sql.len());
    let blank = |out: &mut Vec<u8>, bytes: &[u8]| {
        out.extend(bytes.iter().map(|&b| if b == b'\n' { b'\n' } else { b' ' }));
    };
    let mut i = 0;
    while i < sql.len() {
        let b = sql[i];
        let next = sql.get(i + 1).copied();
        let end = match b {
            b'-' if next == Some(b'-') => find_byte(sql, i + 2, b'\n').unwrap_or(sql.len()),
            b'/' if next == Some(b'*') => {
                if sql.get(i + 2) == Some(&b'!') {
                    counts.add(MY_EXEC_COMMENT);
                }
                find_seq(sql, i + 2, b"*/").map_or(sql.len(), |p| p + 2)
            }
            b'\'' | b'"' => end_of_quoted(sql, i, b),
            b'`' => {
                counts.add(MY_BACKTICK);
                end_of_quoted(sql, i, b'`')
            }
            b'$' if i == 0 || !is_word_byte(sql[i - 1]) => match dollar_tag(sql, i) {
                Some(tag_len) => {
                    counts.add(PG_DOLLAR);
                    let tag = &sql[i..i + tag_len];
                    find_seq(sql, i + tag_len, tag).map_or(sql.len(), |p| p + tag_len)
                }
                None => i,
            },
            _ => i,
        };
        if end > i {
            blank(&mut out, &sql[i..end]);
            i = end;
        } else {
            out.push(b.to_ascii_uppercase());
            i += 1;
        }
    }
    out
}

/// End (exclusive) of a quoted run starting at `start`; a doubled quote is an
/// escaped quote. Unterminated runs end at the end of input.
fn end_of_quoted(sql: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < sql.len() {
        if sql[i] == quote {
            if sql.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    sql.len()
}

/// Length of a PostgreSQL dollar-quote tag (`$$` or `$tag$`) at `start`.
fn dollar_tag(sql: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < sql.len() && (sql[i].is_ascii_alphanumeric() || sql[i] == b'_' || sql[i] >= 0x80) {
        if i == start + 1 && sql[i].is_ascii_digit() {
            return None; // `$1` is a parameter, not a tag.
        }
        i += 1;
    }
    (sql.get(i) == Some(&b'$')).then_some(i + 1 - start)
}

fn find_byte(hay: &[u8], from: usize, needle: u8) -> Option<usize> {
    hay.get(from..)?
        .iter()
        .position(|&b| b == needle)
        .map(|p| p + from)
}

fn find_seq(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    hay.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// Scans blanked, uppercased code for keyword and punctuation markers.
fn scan_code(code: &[u8], counts: &mut MarkerCounts) {
    let next_non_space = |from: usize| {
        code.get(from..)
            .and_then(|rest| rest.iter().position(|b| !b.is_ascii_whitespace()))
            .map(|p| p + from)
    };
    let mut prev_word: &[u8] = b"";
    let mut i = 0;
    while i < code.len() {
        let b = code[i];
        if b == b':' && code.get(i + 1) == Some(&b':') {
            counts.add(PG_CAST);
            i += 2;
            continue;
        }
        if !is_word_byte(b) {
            i += 1;
            continue;
        }
        let start = i;
        while i < code.len() && is_word_byte(code[i]) {
            i += 1;
        }
        let word = &code[start..i];
        match word {
            b"SERIAL" | b"BIGSERIAL" | b"SMALLSERIAL" => counts.add(PG_SERIAL),
            b"JSONB" => counts.add(PG_JSONB),
            b"TIMESTAMPTZ" => counts.add(PG_TIMESTAMPTZ),
            b"BYTEA" => counts.add(PG_BYTEA),
            b"EXTENSION" if prev_word == b"CREATE" => counts.add(PG_EXTENSION),
            b"AUTO_INCREMENT" => counts.add(MY_AUTO_INCREMENT),
            b"UNSIGNED" => counts.add(MY_UNSIGNED),
            b"ENGINE" => {
                if let Some(eq) = next_non_space(i)
                    && code[eq] == b'='
                {
                    let engine = next_word(code, eq + 1);
                    let clickhouse = engine.windows(9).any(|w| w == b"MERGETREE")
                        || CLICKHOUSE_ENGINES.iter().any(|e| e.as_bytes() == engine);
                    if !clickhouse {
                        counts.add(MY_ENGINE);
                    }
                }
            }
            b"AUTOINCREMENT" => counts.add(LITE_AUTOINCREMENT),
            b"ROWID" if prev_word == b"WITHOUT" => counts.add(LITE_WITHOUT_ROWID),
            b"PRAGMA" => counts.add(LITE_PRAGMA),
            b"LOWCARDINALITY" => counts.add(CH_LOWCARDINALITY),
            b"UINT8" | b"UINT16" | b"UINT32" | b"UINT64" | b"UINT128" | b"UINT256" => {
                counts.add(CH_UINT)
            }
            b"DATETIME64" => counts.add(CH_DATETIME64),
            b"IDENTITY" if code.get(i) == Some(&b'(') => counts.add(MS_IDENTITY),
            b"NVARCHAR" => counts.add(MS_NVARCHAR),
            b"GO" if alone_on_line(code, start, i) => counts.add(MS_GO),
            b"UNIQUEIDENTIFIER" => counts.add(MS_UNIQUEIDENTIFIER),
            b"DATETIME2" => counts.add(MS_DATETIME2),
            b"DBO" if start > 0 && code[start - 1] == b'[' && code.get(i) == Some(&b']') => {
                counts.add(MS_DBO)
            }
            b"VARCHAR2" | b"NVARCHAR2" => counts.add(ORA_VARCHAR2),
            _ if word.windows(9).any(|w| w == b"MERGETREE") => counts.add(CH_MERGETREE),
            _ => {}
        }
        prev_word = word;
    }
}

fn next_word(code: &[u8], from: usize) -> &[u8] {
    let rest = code.get(from..).unwrap_or(b"");
    let start = rest
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(rest.len());
    let len = rest[start..]
        .iter()
        .position(|&b| !is_word_byte(b))
        .unwrap_or(rest.len() - start);
    &rest[start..start + len]
}

/// `GO` batch separator: only whitespace (or a repeat count) around it on
/// its line.
fn alone_on_line(code: &[u8], start: usize, end: usize) -> bool {
    let line_start = code[..start]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |p| p + 1);
    let line_end = find_byte(code, end, b'\n').unwrap_or(code.len());
    code[line_start..start].iter().all(u8::is_ascii_whitespace)
        && code[end..line_end]
            .iter()
            .all(|b| b.is_ascii_whitespace() || b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(sql: &str) -> MarkerCounts {
        let mut c = MarkerCounts::default();
        scan_sql(sql, &mut c);
        c
    }

    #[test]
    fn comments_and_strings_do_not_count() {
        let c = counts(
            "-- JSONB AUTO_INCREMENT\n/* ENGINE=InnoDB `x` */\n\
             INSERT INTO t VALUES ('JSONB `y` ::', \"AUTOINCREMENT\");\n",
        );
        assert!(c.is_empty(), "{c:?}");
    }

    #[test]
    fn postgres_markers() {
        let c = counts(
            "CREATE TABLE t (id bigserial, d jsonb, at timestamptz);\n\
             SELECT '1'::int;\nCREATE FUNCTION f() RETURNS int AS $fn$ SELECT `x` $fn$;\n\
             SELECT $1;",
        );
        assert_eq!(c.get("SERIAL"), 1);
        assert_eq!(c.get("JSONB"), 1);
        assert_eq!(c.get("TIMESTAMPTZ"), 1);
        assert_eq!(c.get("::"), 1);
        assert_eq!(c.get("$$"), 1);
        assert_eq!(c.get("`"), 0, "backtick inside a dollar-quoted body");
    }

    #[test]
    fn clickhouse_engine_is_not_mysql_engine() {
        let c = counts("CREATE TABLE t (id UInt64) ENGINE = ReplacingMergeTree() ORDER BY id;");
        assert_eq!(c.get("ENGINE="), 0);
        assert_eq!(c.get("MergeTree"), 1);
        assert_eq!(c.get("UInt8..UInt256"), 1);
        let c = counts("CREATE TABLE t (id INT) ENGINE=InnoDB;");
        assert_eq!(c.get("ENGINE="), 1);
    }

    #[test]
    fn tsql_markers() {
        let c = counts(
            "CREATE TABLE [dbo].[t] (id INT IDENTITY(1,1), n NVARCHAR(10), o NVARCHAR2(5))\ngo\n",
        );
        assert_eq!(c.get("IDENTITY("), 1);
        assert_eq!(c.get("NVARCHAR"), 1);
        assert_eq!(c.get("GO"), 1);
        assert_eq!(c.get("[dbo]"), 1);
        assert_eq!(c.get("VARCHAR2"), 1);
        assert_eq!(counts("SELECT 1 AS go;").get("GO"), 0);
        assert_eq!(
            counts("ALTER TABLE t ADD c INT GENERATED ALWAYS AS IDENTITY (START 1);")
                .get("IDENTITY("),
            0
        );
    }

    #[test]
    fn sqlite_markers() {
        let c = counts(
            "PRAGMA foreign_keys = ON;\nCREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT) WITHOUT ROWID;",
        );
        assert_eq!(c.get("PRAGMA"), 1);
        assert_eq!(c.get("AUTOINCREMENT"), 1);
        assert_eq!(c.get("WITHOUT ROWID"), 1);
        assert_eq!(c.get("AUTO_INCREMENT"), 0);
    }

    #[test]
    fn mysql_exec_comment_counts_but_its_body_does_not() {
        let c = counts("/*!40101 SET NAMES utf8mb4 JSONB */;");
        assert_eq!(c.get("/*!"), 1);
        assert_eq!(c.get("JSONB"), 0);
    }

    #[test]
    fn unterminated_quotes_do_not_panic() {
        for sql in [
            "'abc",
            "\"abc",
            "`abc",
            "$$ body",
            "/* x",
            "$tag$ x $tag",
            "$",
            "::",
        ] {
            let _ = counts(sql);
        }
    }

    #[test]
    fn non_ascii_text_is_handled() {
        let c = counts("CREATE TABLE t (naïve jsonb, \u{feff}x int); -- héllo");
        assert_eq!(c.get("JSONB"), 1);
    }
}
