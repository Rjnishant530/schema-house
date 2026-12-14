//! SQLite DDL. Foreign keys are always declared inline: SQLite has no
//! `ALTER TABLE ... ADD CONSTRAINT`, and it does not check references at `CREATE`
//! time, so cyclic references are fine. There are no comments, types or schemas.

use sh_model::{Column, Dialect, Identity, Table};

use super::{FkPlacement, SqlDialect};

pub(crate) struct Sqlite;

impl SqlDialect for Sqlite {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    fn fk_placement(&self) -> FkPlacement {
        FkPlacement::Inline
    }

    /// `AUTOINCREMENT` is only valid on a single-column `INTEGER PRIMARY KEY`
    /// declared on the column.
    fn inline_pk_column<'t>(&self, table: &'t Table) -> Option<&'t Column> {
        let pk = table.primary_key.as_ref()?;
        let [only] = pk.columns.as_slice() else {
            return None;
        };
        table
            .column(only)
            .filter(|c| c.identity == Some(Identity::AutoIncrement))
    }

    fn column(&self, table: &Table, c: &Column, inline_pk: bool) -> String {
        let mut s = self.ident(&c.name);
        if !c.data_type.is_empty() {
            s.push(' ');
            s.push_str(&c.data_type);
        }
        if !c.nullable {
            s.push_str(" NOT NULL");
        }
        if inline_pk {
            let name = table.primary_key.as_ref().and_then(|pk| pk.name.as_ref());
            s.push_str(&format!(
                " {}PRIMARY KEY AUTOINCREMENT",
                self.constraint_prefix(name)
            ));
        }
        if let Some(g) = &c.generated {
            s.push_str(&format!(" GENERATED ALWAYS AS ({g})"));
        } else if let Some(d) = &c.default {
            s.push_str(&format!(" DEFAULT {d}"));
        }
        s
    }

    // SQLite has no COMMENT statement: the default `comments` writes them as SQL comments.
}
