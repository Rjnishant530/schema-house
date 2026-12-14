//! ClickHouse DDL (best effort). Tables use `MergeTree` ordered by the primary key;
//! ClickHouse has no foreign keys, unique constraints or secondary B-tree indexes,
//! so those are written as comments.

use sh_model::{Column, Dialect, Index, QualifiedName, Table};

use super::{FkPlacement, SqlDialect, comment_line, display_name, quote_with};

pub(crate) struct ClickHouse;

impl SqlDialect for ClickHouse {
    fn dialect(&self) -> Dialect {
        Dialect::ClickHouse
    }

    fn ident(&self, s: &str) -> String {
        quote_with(s, '`', '`')
    }

    /// ClickHouse has no secondary indexes; a `minmax` data-skipping index is
    /// the general-purpose stand-in.
    fn fix_create_index(&self, table: &Table, index: &Index) -> String {
        format!(
            "ALTER TABLE {} ADD INDEX {} ({}) TYPE minmax GRANULARITY 1",
            self.table_name(&table.name),
            self.ident(&index.name),
            self.ident_list(&index.columns)
        )
    }

    fn drop_index(&self, table: &QualifiedName, name: &str) -> String {
        format!(
            "ALTER TABLE {} DROP INDEX {}",
            self.table_name(table),
            self.ident(name)
        )
    }

    fn string(&self, s: &str) -> String {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }

    fn fk_placement(&self) -> FkPlacement {
        FkPlacement::Comment
    }

    fn column(&self, _table: &Table, c: &Column, _inline_pk: bool) -> String {
        let mut s = format!("{} {}", self.ident(&c.name), c.data_type);
        if let Some(g) = &c.generated {
            s.push_str(&format!(" MATERIALIZED {g}"));
        } else if let Some(d) = &c.default {
            s.push_str(&format!(" DEFAULT {d}"));
        }
        if let Some(comment) = &c.comment {
            s.push_str(&format!(" COMMENT {}", self.string(comment)));
        }
        s
    }

    fn primary_key_clause(&self, _table: &Table) -> Option<String> {
        // The key goes into ORDER BY in the table suffix.
        None
    }

    fn supports_unique(&self) -> bool {
        false
    }

    fn table_suffix(&self, table: &Table) -> String {
        let order = match &table.primary_key {
            Some(pk) if !pk.columns.is_empty() => format!("({})", self.ident_list(&pk.columns)),
            _ => "tuple()".to_owned(),
        };
        let mut s = format!("\nENGINE = MergeTree\nORDER BY {order}");
        if let Some(c) = &table.comment {
            s.push_str(&format!("\nCOMMENT {}", self.string(c)));
        }
        s
    }

    fn comments(&self, _table: &Table) -> Vec<String> {
        Vec::new()
    }

    fn create_index(&self, table: &Table, index: &Index) -> String {
        comment_line(&format!(
            "index {} on {} ({}) is not exported for ClickHouse",
            index.name,
            display_name(&table.name),
            index.columns.join(", ")
        ))
    }
}
