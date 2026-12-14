//! The rules parse and emit share (KTD3), so the two directions cannot
//! drift apart.

use sh_model::{Dialect, FkAction, Identity};

/// The schema unqualified DBML names resolve to, and the schema export
/// leaves out: the rule `sh-ddl` applies to unqualified SQL names
/// (`public` for PostgreSQL and CockroachDB, `dbo` for SQL Server, the empty
/// string for schemaless dialects and for Oracle, whose default schema is
/// the connecting user).
pub fn default_schema(dialect: Dialect) -> &'static str {
    dialect.default_schema().unwrap_or("")
}

/// The schema a DBML name with optional `schema` part maps to. Schemaless
/// dialects always use `""`, as `sh-ddl` does.
pub fn schema_for(dialect: Dialect, written: Option<&str>) -> String {
    if !dialect.uses_schemas() {
        return String::new();
    }
    match written {
        Some(s) => s.to_owned(),
        None => default_schema(dialect).to_owned(),
    }
}

/// The identity a DBML `increment` column gets: the dialect's natural one.
pub fn increment_identity(dialect: Dialect) -> Identity {
    match dialect {
        Dialect::MySql | Dialect::MariaDb | Dialect::Sqlite => Identity::AutoIncrement,
        _ => Identity::ByDefault,
    }
}

/// The `database_type` export writes for `dialect`.
pub fn database_type_for(dialect: Dialect) -> &'static str {
    dialect.display_name()
}

/// Maps a `Project { database_type }` value to a dialect, ignoring case,
/// surrounding whitespace, spaces and `-` / `_`. `None` for anything that
/// is not a supported database.
pub fn dialect_from_database_type(value: &str) -> Option<Dialect> {
    let key: String = value
        .trim()
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect();
    let dialect = match key.as_str() {
        "postgresql" | "postgres" | "pg" => Dialect::PostgreSql,
        "mysql" => Dialect::MySql,
        "mariadb" => Dialect::MariaDb,
        "sqlite" | "sqlite3" => Dialect::Sqlite,
        "cockroachdb" | "cockroach" => Dialect::CockroachDb,
        "clickhouse" => Dialect::ClickHouse,
        "sqlserver" | "mssql" | "microsoftsqlserver" => Dialect::SqlServer,
        "oracle" => Dialect::Oracle,
        _ => return None,
    };
    Some(dialect)
}

/// DBML spelling of a referential action.
pub fn fk_action_word(action: FkAction) -> &'static str {
    match action {
        FkAction::NoAction => "no action",
        FkAction::Restrict => "restrict",
        FkAction::Cascade => "cascade",
        FkAction::SetNull => "set null",
        FkAction::SetDefault => "set default",
    }
}

/// Parses a DBML referential action (words already lowercased and joined
/// by single spaces).
pub fn fk_action_from_word(word: &str) -> Option<FkAction> {
    Some(match word {
        "no action" => FkAction::NoAction,
        "restrict" => FkAction::Restrict,
        "cascade" => FkAction::Cascade,
        "set null" => FkAction::SetNull,
        "set default" => FkAction::SetDefault,
        _ => return None,
    })
}

/// Index methods DBML's `type` setting carries; others become comments.
pub const INDEX_TYPES: [&str; 2] = ["btree", "hash"];

/// Suffix the model uses for a descending index column (`created_at DESC`).
pub const DESC_SUFFIX: &str = " DESC";

/// The name an unnamed DBML index gets: `<table>_<part>_..._idx`, with
/// expression parts written as `expr`. Export writes this name explicitly
/// for unnamed composite unique constraints, so they come back with it.
pub fn default_index_name(table: &str, parts: &[IndexPart<'_>]) -> String {
    let mut name = String::from(table);
    for part in parts {
        name.push('_');
        match part {
            IndexPart::Column(c) => name.push_str(c),
            IndexPart::Expression => name.push_str("expr"),
        }
    }
    name.push_str("_idx");
    name
}

/// One part of an index, for [`default_index_name`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexPart<'a> {
    Column(&'a str),
    Expression,
}

/// Whether `s` is a plain number literal (`12`, `-3`, `1.5`), which DBML
/// writes without quotes.
pub fn is_number(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    let mut parts = digits.splitn(2, '.');
    let int = parts.next().unwrap_or("");
    let frac = parts.next();
    !int.is_empty()
        && int.bytes().all(|b| b.is_ascii_digit())
        && frac.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}

/// The model default for a DBML `default: 'text'`: a SQL string literal.
pub fn sql_string_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The text of a SQL string literal `'...'` (with `''` escapes and nothing
/// after it), or `None` when `s` is anything else.
pub fn sql_string_content(s: &str) -> Option<String> {
    let inner = s.strip_prefix('\'')?.strip_suffix('\'')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\'' && chars.next() != Some('\'') {
            return None;
        }
        out.push(c);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        for ok in ["0", "12", "-3", "1.5", "-0.25"] {
            assert!(is_number(ok), "{ok}");
        }
        for bad in ["", "-", "1.", ".5", "1e5", "0x1", "1.2.3", "--1"] {
            assert!(!is_number(bad), "{bad}");
        }
    }

    #[test]
    fn sql_strings_round_trip() {
        for s in ["", "abc", "it's", "''", "a\nb"] {
            assert_eq!(
                sql_string_content(&sql_string_literal(s)).as_deref(),
                Some(s)
            );
        }
        assert_eq!(sql_string_content("'a'::text"), None);
        assert_eq!(sql_string_content("'a'b'"), None);
        assert_eq!(sql_string_content("now()"), None);
    }
}
