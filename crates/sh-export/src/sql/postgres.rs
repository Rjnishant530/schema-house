//! PostgreSQL (and CockroachDB) DDL.
//!
//! Sequences: a catalog build reports a `serial` column as `integer` with
//! `DEFAULT nextval('<table>_<column>_seq'::regclass)` and does not list the
//! sequence it owns. Such a column is written back as `serial` / `bigserial` /
//! `smallserial` (PostgreSQL only), which creates the same owned sequence.
//! Every other `nextval('<seq>')` default gets a `CREATE SEQUENCE IF NOT
//! EXISTS <seq>` before the tables, so the exported DDL never references a
//! sequence it does not create.

use std::collections::BTreeSet;

use sh_model::{Column, Dialect, Identity, Index, QualifiedName, SchemaModel, Table, TableKind};

use super::{SqlDialect, comment_on_statements};

/// PostgreSQL's identifier length limit (`NAMEDATALEN - 1`).
const MAX_IDENT_BYTES: usize = 63;

pub(crate) struct Postgres {
    dialect: Dialect,
    /// `(schema, name)` of the sequences the model lists as unrepresented
    /// objects (not owned by a column in a catalog build).
    listed_sequences: BTreeSet<(String, String)>,
}

impl Postgres {
    pub(crate) fn new(dialect: Dialect, schema: &SchemaModel) -> Self {
        let listed_sequences = schema
            .unrepresented
            .iter()
            .filter(|u| u.kind == "sequence")
            .map(|u| (u.schema.clone(), u.name.clone()))
            .collect();
        Postgres {
            dialect,
            listed_sequences,
        }
    }

    /// `serial` / `bigserial` / `smallserial` when `c` is what a catalog build
    /// reports for a column declared that way: PostgreSQL, an integer type,
    /// `NOT NULL`, no identity / generation, and a `nextval` default on the
    /// implicit `<table>_<column>_seq` sequence (in the table's schema) that is
    /// not listed as a stand-alone sequence.
    fn serial_type(&self, table: &Table, c: &Column) -> Option<&'static str> {
        if self.dialect != Dialect::PostgreSql
            || c.nullable
            || c.identity.is_some()
            || c.generated.is_some()
        {
            return None;
        }
        let serial = match c.data_type.to_ascii_lowercase().as_str() {
            "integer" | "int" | "int4" => "serial",
            "bigint" | "int8" => "bigserial",
            "smallint" | "int2" => "smallserial",
            _ => return None,
        };
        let (schema, name) = nextval_sequence(c.default.as_deref()?)?;
        let implicit = format!("{}_{}_seq", table.name.name, c.name);
        let same_schema = match &schema {
            Some(s) => *s == table.name.schema,
            None => matches!(table.name.schema.as_str(), "" | "public"),
        };
        (name == implicit
            && implicit.len() <= MAX_IDENT_BYTES
            && same_schema
            && !self.is_listed(schema.as_deref(), &name))
        .then_some(serial)
    }

    fn is_listed(&self, schema: Option<&str>, name: &str) -> bool {
        self.listed_sequences
            .iter()
            .any(|(s, n)| n == name && schema.is_none_or(|schema| schema == s))
    }

    /// `CREATE SEQUENCE IF NOT EXISTS` for every sequence a `nextval` default
    /// references, except the implicit sequences of columns written as serials.
    fn sequences(&self, schema: &SchemaModel) -> Vec<String> {
        let mut names = BTreeSet::new();
        for t in schema.tables.values() {
            for c in &t.columns {
                if c.generated.is_some() || self.serial_type(t, c).is_some() {
                    continue;
                }
                if let Some((s, n)) = c.default.as_deref().and_then(nextval_sequence) {
                    names.insert(match s {
                        Some(s) => format!("{}.{}", self.ident(&s), self.ident(&n)),
                        None => self.ident(&n),
                    });
                }
            }
        }
        names
            .into_iter()
            .map(|n| format!("CREATE SEQUENCE IF NOT EXISTS {n}"))
            .collect()
    }
}

/// The sequence of a `nextval('<seq>')` / `nextval('<seq>'::regclass)` default as
/// `(schema, name)`, with the regclass text's identifier rules applied
/// (unquoted parts fold to lower case, `"..."` parts keep theirs). `None` for
/// any other default or a sequence name that is not a plain (qualified)
/// identifier.
fn nextval_sequence(default: &str) -> Option<(Option<String>, String)> {
    let t = default.trim();
    let head = t.get(..8)?;
    if !head.eq_ignore_ascii_case("nextval(") {
        return None;
    }
    let inner = t[8..].strip_suffix(')')?.trim();
    let inner = match inner
        .len()
        .checked_sub(10)
        .and_then(|at| inner.split_at_checked(at))
    {
        Some((head, cast)) if cast.eq_ignore_ascii_case("::regclass") => head.trim_end(),
        _ => inner,
    };
    let literal = inner.strip_prefix('\'')?.strip_suffix('\'')?;
    // A lone quote would end the literal early: not a single literal.
    if literal.replace("''", "").contains('\'') {
        return None;
    }
    let mut parts = parse_qualified_ident(&literal.replace("''", "'"))?;
    let name = parts.pop()?;
    match parts.len() {
        0 => Some((None, name)),
        1 => Some((parts.pop(), name)),
        _ => None,
    }
}

/// `a`, `"A b"`, `s.a`, `"S"."a"`, ... as identifier parts (at most 3).
fn parse_qualified_ident(s: &str) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let mut chars = s.chars().peekable();
    loop {
        let mut part = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            loop {
                match chars.next()? {
                    '"' if chars.peek() == Some(&'"') => {
                        chars.next();
                        part.push('"');
                    }
                    '"' => break,
                    c => part.push(c),
                }
            }
            if part.is_empty() {
                return None;
            }
        } else {
            while let Some(&c) = chars.peek() {
                let ok = if part.is_empty() {
                    c.is_alphabetic() || c == '_'
                } else {
                    c.is_alphanumeric() || c == '_' || c == '$'
                };
                if !ok {
                    break;
                }
                part.extend(c.to_lowercase());
                chars.next();
            }
            if part.is_empty() {
                return None;
            }
        }
        parts.push(part);
        match chars.next() {
            None => break,
            Some('.') if parts.len() < 3 => {}
            Some(_) => return None,
        }
    }
    Some(parts)
}

impl SqlDialect for Postgres {
    fn dialect(&self) -> Dialect {
        self.dialect
    }

    fn max_ident_bytes(&self) -> Option<usize> {
        Some(MAX_IDENT_BYTES)
    }

    /// CockroachDB names an index through its table: `table@index`.
    fn drop_index(&self, table: &QualifiedName, name: &str) -> String {
        if self.dialect == Dialect::CockroachDb {
            format!("DROP INDEX {}@{}", self.table_name(table), self.ident(name))
        } else {
            format!("DROP INDEX {}", self.index_in_schema(table, name))
        }
    }

    fn create_schema(&self, schema: &str) -> Option<String> {
        Some(format!(
            "CREATE SCHEMA IF NOT EXISTS {}",
            self.ident(schema)
        ))
    }

    fn types(&self, schema: &SchemaModel) -> Vec<String> {
        let mut out = self.sequences(schema);
        for e in schema.enums.values() {
            let values: Vec<String> = e.values.iter().map(|v| self.string(v)).collect();
            out.push(format!(
                "CREATE TYPE {} AS ENUM ({})",
                self.table_name(&e.name),
                values.join(", ")
            ));
        }
        for c in schema.composites.values() {
            let fields: Vec<String> = c
                .fields
                .iter()
                .map(|f| format!("{} {}", self.ident(&f.name), f.data_type))
                .collect();
            out.push(format!(
                "CREATE TYPE {} AS ({})",
                self.table_name(&c.name),
                fields.join(", ")
            ));
        }
        out
    }

    fn column(&self, table: &Table, c: &Column, _inline_pk: bool) -> String {
        if let Some(serial) = self.serial_type(table, c) {
            // `serial` implies the `nextval` default and `NOT NULL`.
            return format!("{} {serial} NOT NULL", self.ident(&c.name));
        }
        let mut s = format!("{} {}", self.ident(&c.name), c.data_type);
        if let Some(g) = &c.generated {
            s.push_str(&format!(" GENERATED ALWAYS AS ({g}) STORED"));
        } else if let Some(d) = &c.default {
            s.push_str(&format!(" DEFAULT {d}"));
        }
        match c.identity {
            Some(Identity::Always) => s.push_str(" GENERATED ALWAYS AS IDENTITY"),
            Some(Identity::ByDefault | Identity::AutoIncrement) => {
                s.push_str(" GENERATED BY DEFAULT AS IDENTITY");
            }
            None => {}
        }
        if !c.nullable {
            s.push_str(" NOT NULL");
        }
        s
    }

    fn comments(&self, table: &Table) -> Vec<String> {
        let kind = match table.kind {
            TableKind::Table => "TABLE",
            TableKind::View => "VIEW",
            TableKind::MaterializedView => "MATERIALIZED VIEW",
        };
        comment_on_statements(self, table, kind)
    }

    fn create_index(&self, table: &Table, index: &Index) -> String {
        let mut s = String::from("CREATE ");
        if index.unique {
            s.push_str("UNIQUE ");
        }
        s.push_str(&format!(
            "INDEX {} ON {}",
            self.ident(&index.name),
            self.table_name(&table.name)
        ));
        if let Some(m) = &index.method {
            s.push_str(&format!(" USING {m}"));
        }
        s.push_str(&format!(" ({})", self.index_columns(table, &index.columns)));
        if let Some(p) = &index.predicate {
            s.push_str(&format!(" WHERE {p}"));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seq(d: &str) -> Option<(Option<String>, String)> {
        nextval_sequence(d)
    }

    #[test]
    fn nextval_sequence_names() {
        let s = |x: &str| Some(x.to_string());
        assert_eq!(
            seq("nextval('t_id_seq'::regclass)"),
            Some((None, "t_id_seq".into()))
        );
        assert_eq!(seq("NEXTVAL('MySeq')"), Some((None, "myseq".into())));
        assert_eq!(
            seq("nextval('public.t_id_seq'::REGCLASS)"),
            Some((s("public"), "t_id_seq".into()))
        );
        assert_eq!(
            seq("nextval('sales.\"Orders_id_seq\"'::regclass)"),
            Some((s("sales"), "Orders_id_seq".into()))
        );
        assert_eq!(
            seq("nextval('\"it''s \"\"q\"\"\"'::regclass)"),
            Some((None, "it's \"q\"".into()))
        );
        // Not a plain sequence name: never turned into a CREATE SEQUENCE.
        for d in [
            "nextval('x; DROP TABLE y'::regclass)",
            "nextval('a.b.c.d')",
            "nextval('a'||'b')",
            "nextval('')",
            "nextval('\"\"')",
            "now()",
            "nextval('x'::regclass) + 1",
        ] {
            assert_eq!(seq(d), None, "{d}");
        }
    }
}
