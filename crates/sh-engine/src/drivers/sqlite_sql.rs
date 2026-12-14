//! Recover the parts of SQLite's stored `CREATE` statements that no PRAGMA
//! exposes: CHECK constraints, generated-column expressions, AUTOINCREMENT,
//! constraint names, index expressions and partial-index predicates, and the
//! query of a view. The input is the `sql` column of `sqlite_schema`, which
//! SQLite stores verbatim; anything unrecognized is simply skipped.

use super::sql_lex::{
    Flavor, Kind, Token, matching_paren, span_text, split_top_level_commas, tokenize,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ColumnSql {
    pub name: String,
    pub generated: Option<String>,
    pub autoincrement: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConstraintKind {
    PrimaryKey,
    Unique,
    ForeignKey,
}

/// A named table or column constraint (names are not exposed by PRAGMAs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NamedConstraint {
    pub name: String,
    pub kind: ConstraintKind,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TableSql {
    pub columns: Vec<ColumnSql>,
    /// `(constraint name, expression)` in declaration order.
    pub checks: Vec<(Option<String>, String)>,
    pub named: Vec<NamedConstraint>,
}

impl TableSql {
    pub fn column(&self, name: &str) -> Option<&ColumnSql> {
        self.columns
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// Name of the constraint of `kind` over exactly `columns` (case-insensitive).
    pub fn constraint_name(&self, kind: ConstraintKind, columns: &[String]) -> Option<String> {
        self.named
            .iter()
            .find(|c| {
                c.kind == kind
                    && c.columns.len() == columns.len()
                    && c.columns
                        .iter()
                        .zip(columns)
                        .all(|(a, b)| a.eq_ignore_ascii_case(b))
            })
            .map(|c| c.name.clone())
    }
}

fn ident_list(sql: &str, tokens: &[Token]) -> Vec<String> {
    split_top_level_commas(tokens)
        .into_iter()
        .filter_map(|item| item.first().and_then(|t| t.ident(sql)))
        .collect()
}

/// Expression between the `(` at `open` and its match, plus the index after it.
fn paren_expr(sql: &str, tokens: &[Token], open: usize) -> Option<(String, usize)> {
    if !tokens.get(open)?.is_punct('(') {
        return None;
    }
    let close = matching_paren(tokens, open)?;
    let text = if close > open + 1 {
        span_text(sql, &tokens[open + 1..close]).to_string()
    } else {
        String::new()
    };
    Some((text, close + 1))
}

/// Parse a `CREATE TABLE` statement.
pub(crate) fn parse_create_table(sql: &str) -> TableSql {
    let tokens = tokenize(sql, Flavor::SQLITE);
    let mut out = TableSql::default();
    let Some(open) = tokens.iter().position(|t| t.is_punct('(')) else {
        return out;
    };
    let Some(close) = matching_paren(&tokens, open) else {
        return out;
    };
    for item in split_top_level_commas(&tokens[open + 1..close]) {
        let Some(first) = item.first() else { continue };
        let is_table_constraint = ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"]
            .iter()
            .any(|kw| first.is_kw(sql, kw));
        if is_table_constraint {
            parse_constraints(sql, item, None, &mut out);
        } else if let Some(name) = first.ident(sql) {
            let mut col = ColumnSql {
                name: name.clone(),
                ..ColumnSql::default()
            };
            let mut i = 1;
            while i < item.len() {
                if item[i].is_kw(sql, "AUTOINCREMENT") {
                    col.autoincrement = true;
                } else if item[i].is_kw(sql, "AS")
                    && let Some((expr, next)) = paren_expr(sql, item, i + 1)
                {
                    col.generated = Some(expr);
                    i = next;
                    continue;
                }
                i += 1;
            }
            parse_constraints(sql, &item[1..], Some(&name), &mut out);
            out.columns.push(col);
        }
    }
    out
}

/// Collect CHECKs and named constraints from a table constraint or from the
/// tail of a column definition (`column` set).
fn parse_constraints(sql: &str, tokens: &[Token], column: Option<&str>, out: &mut TableSql) {
    let mut pending_name: Option<String> = None;
    let mut i = 0;
    while i < tokens.len() {
        let t = &tokens[i];
        if t.is_kw(sql, "CONSTRAINT") {
            pending_name = tokens.get(i + 1).and_then(|n| n.ident(sql));
            i += 2;
            continue;
        }
        if t.is_kw(sql, "CHECK")
            && let Some((expr, next)) = paren_expr(sql, tokens, i + 1)
        {
            out.checks.push((pending_name.take(), expr));
            i = next;
            continue;
        }
        let kind = if t.is_kw(sql, "PRIMARY") {
            Some(ConstraintKind::PrimaryKey)
        } else if t.is_kw(sql, "UNIQUE") {
            Some(ConstraintKind::Unique)
        } else if t.is_kw(sql, "FOREIGN") || (column.is_some() && t.is_kw(sql, "REFERENCES")) {
            Some(ConstraintKind::ForeignKey)
        } else {
            None
        };
        if let Some(kind) = kind {
            let columns = match column {
                Some(c) => vec![c.to_string()],
                None => {
                    // The first parenthesized list after the keyword.
                    let open = (i + 1..tokens.len()).find(|&j| tokens[j].is_punct('('));
                    match open.and_then(|o| matching_paren(tokens, o).map(|c| (o, c))) {
                        Some((o, c)) => ident_list(sql, &tokens[o + 1..c]),
                        None => Vec::new(),
                    }
                }
            };
            if let Some(name) = pending_name.take() {
                out.named.push(NamedConstraint {
                    name,
                    kind,
                    columns,
                });
            }
            // Skip the rest of a table constraint; column constraints continue.
            if column.is_none() {
                return;
            }
        }
        i += 1;
    }
}

/// Key terms and partial-index predicate of a `CREATE INDEX` statement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct IndexSql {
    pub terms: Vec<String>,
    pub predicate: Option<String>,
}

pub(crate) fn parse_create_index(sql: &str) -> IndexSql {
    let tokens = tokenize(sql, Flavor::SQLITE);
    let mut out = IndexSql::default();
    let Some(on) = tokens.iter().position(|t| t.is_kw(sql, "ON")) else {
        return out;
    };
    let Some(open) = (on..tokens.len()).find(|&i| tokens[i].is_punct('(')) else {
        return out;
    };
    let Some(close) = matching_paren(&tokens, open) else {
        return out;
    };
    out.terms = split_top_level_commas(&tokens[open + 1..close])
        .into_iter()
        .map(|item| strip_order_suffix(sql, item))
        .collect();
    if let Some(w) = (close + 1..tokens.len()).find(|&i| tokens[i].is_kw(sql, "WHERE")) {
        let rest: Vec<Token> = tokens[w + 1..]
            .iter()
            .filter(|t| !t.is_punct(';'))
            .cloned()
            .collect();
        let text = span_text(sql, &rest);
        if !text.is_empty() {
            out.predicate = Some(text.to_string());
        }
    }
    out
}

/// An index term without a trailing `ASC`/`DESC`.
fn strip_order_suffix(sql: &str, item: &[Token]) -> String {
    let mut end = item.len();
    if end > 1 && (item[end - 1].is_kw(sql, "ASC") || item[end - 1].is_kw(sql, "DESC")) {
        end -= 1;
    }
    span_text(sql, &item[..end]).to_string()
}

/// The query of a `CREATE VIEW ... AS <query>` statement.
pub(crate) fn view_query(sql: &str) -> Option<String> {
    let tokens = tokenize(sql, Flavor::SQLITE);
    let mut depth = 0i32;
    for (i, t) in tokens.iter().enumerate() {
        match t.kind {
            Kind::Punct('(') => depth += 1,
            Kind::Punct(')') => depth -= 1,
            _ if depth == 0 && t.is_kw(sql, "AS") => {
                let rest = &tokens[i + 1..];
                let rest = match rest.last() {
                    Some(last) if last.is_punct(';') => &rest[..rest.len() - 1],
                    _ => rest,
                };
                let text = span_text(sql, rest);
                return (!text.is_empty()).then(|| text.to_string());
            }
            _ => {}
        }
    }
    None
}

/// Does this statement start with `VACUUM` (after comments)?
pub(crate) fn is_vacuum(sql: &str) -> bool {
    tokenize(sql, Flavor::SQLITE)
        .first()
        .is_some_and(|t| t.is_kw(sql, "VACUUM"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_checks_generated_and_names() {
        let sql = "CREATE TABLE \"books\" (\n id INTEGER PRIMARY KEY AUTOINCREMENT,\n \
                   author_id INTEGER CONSTRAINT books_author_fk REFERENCES authors (id),\n \
                   price INTEGER CHECK (price >= 0), -- trailing, comment\n \
                   dollars REAL GENERATED ALWAYS AS (price / 100.0) VIRTUAL,\n \
                   [weird col] TEXT AS (upper('a,b')) STORED,\n \
                   CONSTRAINT books_title_check CHECK (length(title) > (0)),\n \
                   CONSTRAINT books_isbn_unique UNIQUE (isbn, \"edition\"),\n \
                   CONSTRAINT books_pair_fk FOREIGN KEY (a, b) REFERENCES p (x, y)\n)";
        let t = parse_create_table(sql);
        let names: Vec<_> = t.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["id", "author_id", "price", "dollars", "weird col"]
        );
        assert!(t.column("ID").unwrap().autoincrement);
        assert_eq!(
            t.column("dollars").unwrap().generated.as_deref(),
            Some("price / 100.0")
        );
        assert_eq!(
            t.column("weird col").unwrap().generated.as_deref(),
            Some("upper('a,b')")
        );
        assert_eq!(
            t.checks,
            vec![
                (None, "price >= 0".to_string()),
                (
                    Some("books_title_check".to_string()),
                    "length(title) > (0)".to_string()
                )
            ]
        );
        assert_eq!(
            t.constraint_name(
                ConstraintKind::Unique,
                &["ISBN".to_string(), "edition".to_string()]
            ),
            Some("books_isbn_unique".to_string())
        );
        assert_eq!(
            t.constraint_name(ConstraintKind::ForeignKey, &["author_id".to_string()]),
            Some("books_author_fk".to_string())
        );
        assert_eq!(
            t.constraint_name(
                ConstraintKind::ForeignKey,
                &["a".to_string(), "b".to_string()]
            ),
            Some("books_pair_fk".to_string())
        );
    }

    #[test]
    fn index_terms_and_predicate() {
        let i = parse_create_index(
            "CREATE UNIQUE INDEX x ON t (lower(title) DESC, \"a\" COLLATE NOCASE, b) WHERE b IS NOT NULL AND c > 0;",
        );
        assert_eq!(i.terms, vec!["lower(title)", "\"a\" COLLATE NOCASE", "b"]);
        assert_eq!(i.predicate.as_deref(), Some("b IS NOT NULL AND c > 0"));
        assert_eq!(parse_create_index("CREATE INDEX y ON t(a)").predicate, None);
    }

    #[test]
    fn view_query_and_vacuum() {
        assert_eq!(
            view_query("CREATE VIEW v (a) AS SELECT 1 AS a").as_deref(),
            Some("SELECT 1 AS a")
        );
        assert!(is_vacuum("  -- c\n /* x */ vacuum into 'f'"));
        assert!(!is_vacuum("SELECT 'VACUUM'"));
    }
}
