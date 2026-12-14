//! SQL Server DDL (best effort): bracketed identifiers, `IDENTITY(1,1)`, `N''`
//! strings. Comments (extended properties) are written as SQL comments.

use sh_model::{Column, Dialect, QualifiedName, Table};

use super::{SqlDialect, quote_with};

pub(crate) struct SqlServer;

impl SqlDialect for SqlServer {
    fn dialect(&self) -> Dialect {
        Dialect::SqlServer
    }

    fn ident(&self, s: &str) -> String {
        quote_with(s, '[', ']')
    }

    fn max_ident_bytes(&self) -> Option<usize> {
        Some(128)
    }

    fn drop_index(&self, table: &QualifiedName, name: &str) -> String {
        format!(
            "DROP INDEX {} ON {}",
            self.ident(name),
            self.table_name(table)
        )
    }

    fn string(&self, s: &str) -> String {
        format!("N'{}'", s.replace('\'', "''"))
    }

    fn create_schema(&self, schema: &str) -> Option<String> {
        // CREATE SCHEMA must be alone in its batch.
        Some(format!(
            "IF SCHEMA_ID({}) IS NULL EXEC({})",
            self.string(schema),
            self.string(&format!("CREATE SCHEMA {}", self.ident(schema)))
        ))
    }

    fn column(&self, _table: &Table, c: &Column, _inline_pk: bool) -> String {
        let mut s = format!("{} ", self.ident(&c.name));
        if let Some(g) = &c.generated {
            s.push_str(&format!("AS ({g}) PERSISTED"));
            return s;
        }
        s.push_str(&c.data_type);
        if c.identity.is_some() {
            s.push_str(" IDENTITY(1,1)");
        }
        s.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
        if let Some(d) = &c.default {
            s.push_str(&format!(" DEFAULT {d}"));
        }
        s
    }
}
