//! Maps SchemaHouse dialects onto `sqlparser` dialects and applies the
//! per-dialect identifier folding rules (KTD8, KTD13).

use sh_model::Dialect;
use sqlparser::ast::Ident;
use sqlparser::dialect::{
    ClickHouseDialect, Dialect as SqlDialect, MsSqlDialect, MySqlDialect, OracleDialect,
    PostgreSqlDialect, SQLiteDialect,
};

/// The `sqlparser` dialect used to parse `dialect`'s DDL. MariaDB parses as
/// MySQL and CockroachDB as PostgreSQL (KTD13).
pub fn sqlparser_dialect(dialect: Dialect) -> Box<dyn SqlDialect> {
    match dialect {
        Dialect::PostgreSql | Dialect::CockroachDb => Box::new(PostgreSqlDialect {}),
        Dialect::MySql | Dialect::MariaDb => Box::new(MySqlDialect {}),
        Dialect::Sqlite => Box::new(SQLiteDialect {}),
        Dialect::ClickHouse => Box::new(ClickHouseDialect {}),
        Dialect::SqlServer => Box::new(MsSqlDialect {}),
        Dialect::Oracle => Box::new(OracleDialect),
    }
}

/// How `dialect` stores an identifier written without quotes: PostgreSQL and
/// CockroachDB lower-case it, Oracle upper-cases it, the others keep it as
/// written. Only ASCII letters are folded, as PostgreSQL does for UTF-8
/// databases.
pub fn fold_unquoted(dialect: Dialect, name: &str) -> String {
    match dialect {
        Dialect::PostgreSql | Dialect::CockroachDb => name.to_ascii_lowercase(),
        Dialect::Oracle => name.to_ascii_uppercase(),
        Dialect::MySql
        | Dialect::MariaDb
        | Dialect::Sqlite
        | Dialect::ClickHouse
        | Dialect::SqlServer => name.to_owned(),
    }
}

/// The stored spelling of a parsed identifier: quoted identifiers are kept
/// exactly, unquoted ones are folded with [`fold_unquoted`].
pub(crate) fn fold(dialect: Dialect, ident: &Ident) -> String {
    if ident.quote_style.is_some() {
        ident.value.clone()
    } else {
        fold_unquoted(dialect, &ident.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding_rules() {
        assert_eq!(fold(Dialect::PostgreSql, &Ident::new("Users")), "users");
        assert_eq!(
            fold(Dialect::PostgreSql, &Ident::with_quote('"', "Users")),
            "Users"
        );
        assert_eq!(fold(Dialect::Oracle, &Ident::new("Users")), "USERS");
        assert_eq!(fold(Dialect::MySql, &Ident::new("Users")), "Users");
        assert_eq!(fold(Dialect::SqlServer, &Ident::new("Users")), "Users");
    }
}
