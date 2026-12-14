//! Normalization of index entries, access methods (KTD7) and column types
//! (KTD8), so parse-only and executed builds compare alike (R6).

use sh_model::{Dialect, Index, SchemaModel, Table};

/// One normalized key entry of an index, primary key or unique constraint.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Entry {
    /// A column of the table, with its sort order. `nulls_first` is the
    /// effective placement (explicit, else PostgreSQL's default: first for
    /// `DESC`), so `a DESC` and `a DESC NULLS FIRST` compare equal.
    Column {
        name: String,
        desc: bool,
        nulls_first: bool,
    },
    /// Anything that is not a plain column: an expression or a MySQL
    /// prefix entry such as `name(40)`. Kept as trimmed text.
    Expr(String),
}

impl Entry {
    #[cfg(test)]
    fn column(name: &str) -> Entry {
        Entry::Column {
            name: name.to_owned(),
            desc: false,
            nulls_first: false,
        }
    }

    pub(crate) fn column_name(&self) -> Option<&str> {
        match self {
            Entry::Column { name, .. } => Some(name),
            Entry::Expr(_) => None,
        }
    }
}

/// Normalizes one index entry as the database or the replay spelled it.
pub(crate) fn entry(raw: &str, table: &Table) -> Entry {
    let text = raw.trim();
    let mut rest = text;
    let mut nulls = None;
    if let Some(r) = strip_suffix_word(rest, "NULLS FIRST") {
        (rest, nulls) = (r, Some(true));
    } else if let Some(r) = strip_suffix_word(rest, "NULLS LAST") {
        (rest, nulls) = (r, Some(false));
    }
    let mut desc = false;
    if let Some(r) = strip_suffix_word(rest, "DESC") {
        (rest, desc) = (r, true);
    } else if let Some(r) = strip_suffix_word(rest, "ASC") {
        rest = r;
    }
    let expr = || Entry::Expr(text.to_owned());
    let Some((ident, after)) = leading_identifier(rest) else {
        return expr();
    };
    // What may follow the column is a PostgreSQL operator class
    // (`text_pattern_ops`, `pg_catalog.text_ops`), nothing else.
    let after = after.trim();
    if !after.is_empty() && !is_operator_class(after) {
        return expr();
    }
    match resolve_column(&ident, table) {
        Some(name) => Entry::Column {
            name: name.to_owned(),
            desc,
            nulls_first: nulls.unwrap_or(desc),
        },
        None => expr(),
    }
}

/// Every entry of an index, normalized.
pub(crate) fn index_entries(index: &Index, table: &Table) -> Vec<Entry> {
    index.columns.iter().map(|c| entry(c, table)).collect()
}

/// `text` without a trailing, whitespace-separated `word` (ASCII case
/// ignored).
fn strip_suffix_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let split = text.len().checked_sub(word.len())?;
    if !text.is_char_boundary(split) || !text[split..].eq_ignore_ascii_case(word) {
        return None;
    }
    let head = &text[..split];
    head.ends_with(char::is_whitespace).then(|| head.trim_end())
}

/// A leading identifier, bare or quoted with `"`, `` ` `` or `[]`, and the
/// text after it.
fn leading_identifier(text: &str) -> Option<(String, &str)> {
    let mut chars = text.char_indices();
    let (_, first) = chars.next()?;
    let close = match first {
        '"' => '"',
        '`' => '`',
        '[' => ']',
        c if c.is_alphabetic() || c == '_' => {
            let end = text
                .char_indices()
                .find(|(_, c)| !(c.is_alphanumeric() || *c == '_' || *c == '$'))
                .map_or(text.len(), |(i, _)| i);
            return Some((text[..end].to_owned(), &text[end..]));
        }
        _ => return None,
    };
    let mut ident = String::new();
    let mut iter = text[first.len_utf8()..].char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        if c == close {
            // A doubled closing quote is an escaped quote.
            if close != ']' && iter.peek().is_some_and(|(_, n)| *n == close) {
                iter.next();
                ident.push(c);
                continue;
            }
            let end = first.len_utf8() + i + c.len_utf8();
            return Some((ident, &text[end..]));
        }
        ident.push(c);
    }
    None
}

/// A bare, possibly schema-qualified identifier such as `text_pattern_ops`.
fn is_operator_class(text: &str) -> bool {
    text.split('.').all(|part| {
        !part.is_empty()
            && part.starts_with(|c: char| c.is_alphabetic() || c == '_')
            && part.chars().all(|c| c.is_alphanumeric() || c == '_')
    })
}

/// The table column `ident` names: exactly, or by a unique
/// case-insensitive match.
fn resolve_column<'a>(ident: &str, table: &'a Table) -> Option<&'a str> {
    if let Some(c) = table.column(ident) {
        return Some(&c.name);
    }
    let mut matches = table
        .columns
        .iter()
        .filter(|c| c.name.to_lowercase() == ident.to_lowercase());
    let found = matches.next()?;
    matches.next().is_none().then_some(found.name.as_str())
}

/// The access method an index compares by (KTD7). Primary keys and unique
/// constraints use the dialect's default, `None` here.
pub(crate) fn method(dialect: Dialect, method: Option<&str>) -> String {
    let m = method.map(|m| m.trim().to_lowercase()).unwrap_or_default();
    let default = match dialect {
        // CockroachDB's catalog reports ordinary indexes as `prefix`.
        Dialect::PostgreSql | Dialect::CockroachDb => {
            matches!(m.as_str(), "" | "btree" | "prefix")
        }
        Dialect::MySql | Dialect::MariaDb => matches!(m.as_str(), "" | "btree"),
        Dialect::SqlServer => matches!(m.as_str(), "" | "clustered" | "nonclustered"),
        // Oracle reports a b-tree with a descending or expression key as
        // `FUNCTION-BASED NORMAL`.
        Dialect::Oracle => matches!(m.as_str(), "" | "normal" | "function-based normal"),
        Dialect::Sqlite => true,
        // ClickHouse data-skipping indexes compare by full type.
        Dialect::ClickHouse => false,
    };
    if default { String::new() } else { m }
}

/// A column type reduced to what R3 compares (KTD8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CanonicalType {
    name: String,
    args: String,
    tail: String,
}

/// Canonical form of `data_type` in `dialect`.
pub(crate) fn column_type(dialect: Dialect, data_type: &str) -> CanonicalType {
    let text = squash(data_type);
    let (head, args, tail) = match text.find('(') {
        Some(open) => {
            let close = text[open..].find(')').map_or(text.len(), |i| open + i);
            (
                text[..open].trim().to_owned(),
                text[open + 1..close].to_owned(),
                text.get(close + 1..).unwrap_or_default().trim().to_owned(),
            )
        }
        None => (text, String::new(), String::new()),
    };
    let ty = CanonicalType {
        name: head,
        args,
        tail,
    };
    match dialect {
        Dialect::PostgreSql => postgres_type(ty, false),
        Dialect::CockroachDb => postgres_type(ty, true),
        Dialect::MySql | Dialect::MariaDb => mysql_type(ty),
        Dialect::Sqlite => CanonicalType {
            name: sqlite_affinity(&ty.name, &ty.tail).to_owned(),
            args: ty.args,
            tail: String::new(),
        },
        Dialect::SqlServer | Dialect::Oracle | Dialect::ClickHouse => ty,
    }
}

/// Lowercase, collapse whitespace, and remove spaces inside parentheses.
fn squash(text: &str) -> String {
    let lower = text.trim().to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut depth = 0usize;
    let mut space = false;
    for c in lower.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && depth == 0 && !matches!(c, '(' | ')') && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    out
}

/// Applies a name alias to the full spelling (`name tail`), else to the
/// name alone keeping the tail.
fn alias(ty: CanonicalType, map: impl Fn(&str) -> Option<&'static str>) -> CanonicalType {
    if !ty.tail.is_empty() {
        let full = format!("{} {}", ty.name, ty.tail);
        if let Some(to) = map(&full) {
            return CanonicalType {
                name: to.to_owned(),
                args: ty.args,
                tail: String::new(),
            };
        }
    }
    match map(&ty.name) {
        Some(to) => CanonicalType {
            name: to.to_owned(),
            ..ty
        },
        None => ty,
    }
}

fn postgres_type(ty: CanonicalType, cockroach: bool) -> CanonicalType {
    let name = ty.name.strip_prefix("pg_catalog.").unwrap_or(&ty.name);
    let (base, array) = match name.find("[]") {
        Some(i) => (name[..i].to_owned(), name[i..].to_owned()),
        None => (name.to_owned(), String::new()),
    };
    let ty = CanonicalType { name: base, ..ty };
    let mut ty = alias(ty, |n| {
        // `timestamp(3) with time zone` matches through its full spelling.
        if cockroach {
            match n {
                "int" | "integer" | "int8" | "int64" | "bigint" | "serial" | "serial8"
                | "bigserial" => return Some("bigint"),
                "int4" | "serial4" => return Some("integer"),
                "string" => return Some("text"),
                _ => {}
            }
        }
        Some(match n {
            "int" | "int4" | "integer" | "serial" | "serial4" => "integer",
            "int8" | "bigint" | "bigserial" | "serial8" => "bigint",
            "int2" | "smallint" | "smallserial" | "serial2" => "smallint",
            "varchar" => "character varying",
            "char" | "bpchar" => "character",
            "decimal" => "numeric",
            "bool" => "boolean",
            "timestamptz" | "timestamp with time zone" => "timestamp with time zone",
            "timestamp" | "timestamp without time zone" => "timestamp without time zone",
            "timetz" | "time with time zone" => "time with time zone",
            "time" | "time without time zone" => "time without time zone",
            "float8" | "double precision" => "double precision",
            "float4" | "real" => "real",
            _ => return None,
        })
    });
    ty.name.push_str(&array);
    ty
}

fn mysql_type(ty: CanonicalType) -> CanonicalType {
    let mut ty = alias(ty, |n| {
        Some(match n {
            "integer" => "int",
            "bool" | "boolean" => "tinyint",
            "dec" | "numeric" | "fixed" => "decimal",
            _ => return None,
        })
    });
    // Integer display widths (`int(11)`) do not change the type.
    if matches!(
        ty.name.as_str(),
        "tinyint" | "smallint" | "mediumint" | "int" | "bigint"
    ) {
        ty.args.clear();
    }
    ty
}

/// SQLite's type affinity of a declared type (datatype3, section 3.1).
fn sqlite_affinity(name: &str, tail: &str) -> &'static str {
    let t = format!("{name} {tail}");
    if t.contains("int") {
        "integer"
    } else if t.contains("char") || t.contains("clob") || t.contains("text") {
        "text"
    } else if t.contains("blob") || t.trim().is_empty() {
        "blob"
    } else if t.contains("real") || t.contains("floa") || t.contains("doub") {
        "real"
    } else {
        "numeric"
    }
}

/// Whether `data_type` names a user-defined type the model cannot see
/// inside: an enum, a composite, or an unrepresented `domain` (KTD8).
pub(crate) fn is_user_type(schema: &SchemaModel, data_type: &str) -> bool {
    let text = data_type.trim();
    let text = text.trim_end_matches("[]").trim();
    let parts = split_qualified(text);
    let matches = |s: &str, n: &str| match parts.as_slice() {
        [name] => name.eq_ignore_ascii_case(n),
        [sch, name] => sch.eq_ignore_ascii_case(s) && name.eq_ignore_ascii_case(n),
        _ => false,
    };
    schema
        .enums
        .keys()
        .chain(schema.composites.keys())
        .any(|q| matches(&q.schema, &q.name))
        || schema
            .unrepresented
            .iter()
            .any(|o| o.kind == "domain" && matches(&o.schema, &o.name))
}

/// `a.b`, `"A"."b c"` → parts without quotes.
fn split_qualified(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some((ident, after)) = leading_identifier(rest) {
        parts.push(ident);
        match after.strip_prefix('.') {
            Some(next) => rest = next,
            None => {
                if !after.is_empty() {
                    return Vec::new();
                }
                return parts;
            }
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sh_model::{Column, QualifiedName};

    fn table(cols: &[&str]) -> Table {
        let mut t = Table::new(QualifiedName::new("public", "t"));
        t.columns = cols.iter().map(|c| Column::new(*c, "text")).collect();
        t
    }

    #[test]
    fn entries_strip_quotes_direction_nulls_and_operator_classes() {
        let t = table(&["Order_Id", "email", "name"]);
        assert_eq!(
            entry("\"Order_Id\" DESC NULLS LAST", &t),
            Entry::Column {
                name: "Order_Id".into(),
                desc: true,
                nulls_first: false
            }
        );
        assert_eq!(entry("`email`", &t), Entry::column("email"));
        assert_eq!(entry("[email] ASC", &t), Entry::column("email"));
        assert_eq!(entry("EMAIL", &t), Entry::column("email"));
        assert_eq!(entry("email text_pattern_ops", &t), Entry::column("email"));
        assert_eq!(
            entry("email DESC", &t),
            entry("email DESC NULLS FIRST", &t),
            "PostgreSQL's default null placement"
        );
        assert_eq!(
            entry("lower(email)", &t),
            Entry::Expr("lower(email)".into())
        );
        assert_eq!(entry("name(40)", &t), Entry::Expr("name(40)".into()));
        assert_eq!(entry("missing", &t), Entry::Expr("missing".into()));
    }

    #[test]
    fn ambiguous_case_insensitive_match_is_not_a_column() {
        let t = table(&["Id", "ID"]);
        assert!(matches!(entry("id", &t), Entry::Expr(_)));
        assert_eq!(entry("ID", &t), Entry::column("ID"));
    }

    #[test]
    fn types_squash_whitespace_and_parentheses() {
        assert_eq!(squash("  NUMERIC( 10 ,  2 ) "), "numeric(10,2)");
        assert_eq!(
            squash("timestamp(3)  WITH TIME ZONE"),
            "timestamp(3) with time zone"
        );
        assert_eq!(
            column_type(Dialect::PostgreSql, "timestamptz(3)"),
            column_type(Dialect::PostgreSql, "timestamp(3) with time zone")
        );
        assert_eq!(
            column_type(Dialect::PostgreSql, "int4[]"),
            column_type(Dialect::PostgreSql, "integer[]")
        );
        assert_ne!(
            column_type(Dialect::PostgreSql, "timestamp"),
            column_type(Dialect::PostgreSql, "timestamptz")
        );
    }

    #[test]
    fn user_types_match_with_or_without_schema() {
        let mut s = SchemaModel::new();
        s.insert_enum(sh_model::EnumType {
            name: QualifiedName::new("public", "order_status"),
            values: vec![],
        });
        assert!(is_user_type(&s, "order_status"));
        assert!(is_user_type(&s, "public.order_status"));
        assert!(is_user_type(&s, "\"public\".\"order_status\"[]"));
        assert!(!is_user_type(&s, "text"));
    }
}
