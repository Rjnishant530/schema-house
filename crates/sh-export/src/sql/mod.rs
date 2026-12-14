//! Deterministic SQL DDL export of a [`SchemaModel`], one generator per dialect.
//!
//! Statement order:
//! 1. `CREATE SCHEMA` (schema dialects, non-default schemas), then enum / composite
//!    types.
//! 2. `CREATE TABLE` in foreign-key dependency order (ties and cycles broken by
//!    name), with columns, primary key, unique and check constraints, and every
//!    foreign key whose target table already exists at that point (or is the table
//!    itself). Table / column comments follow each table.
//! 3. Indexes.
//! 4. The remaining (forward / cyclic) foreign keys as
//!    `ALTER TABLE ... ADD CONSTRAINT`. SQLite cannot add constraints later, so it
//!    declares every foreign key inline; it does not check them at `CREATE` time.
//! 5. Views and materialized views (ordered so a view follows the views its text
//!    names), with their comments.
//! 6. Objects the model only lists (functions, triggers, ...) as `--` comments.
//!
//! Identifiers are always quoted (exact case and reserved words survive a round
//! trip); string literals are escaped per dialect. Data types, defaults, check
//! expressions, index expressions and view queries are model text and are written
//! verbatim. For PostgreSQL, MySQL/MariaDB and SQLite, re-parsing the output with
//! `sh_ddl::parse_ddl` yields the same model (for models produced by that parser).
//!
//! [`create_index_sql`] and [`drop_index_sql`] give the copy-only fix statements
//! for schema-lint findings (schema-lint R19, KTD10). They return text only.

mod clickhouse;
mod mysql;
mod oracle;
mod postgres;
mod sqlite;
mod sqlserver;

use std::collections::{BTreeMap, BTreeSet};

use sh_model::{
    CheckConstraint, Column, Dialect, FkAction, ForeignKey, Index, QualifiedName, SchemaModel,
    Table, TableKind, UniqueConstraint,
};

/// Generates DDL for `schema` in `dialect`. Deterministic: the same model always
/// produces the same text (LF line endings, trailing newline).
pub fn export_sql(schema: &SchemaModel, dialect: Dialect) -> String {
    match dialect {
        Dialect::PostgreSql | Dialect::CockroachDb => {
            generate(&postgres::Postgres::new(dialect, schema), schema)
        }
        Dialect::MySql | Dialect::MariaDb => generate(&mysql::MySql(dialect), schema),
        Dialect::Sqlite => generate(&sqlite::Sqlite, schema),
        Dialect::ClickHouse => generate(&clickhouse::ClickHouse, schema),
        Dialect::SqlServer => generate(&sqlserver::SqlServer, schema),
        Dialect::Oracle => generate(&oracle::Oracle, schema),
    }
}

/// `CREATE INDEX` on `columns` of `table`, for a foreign key without an index.
///
/// The index is named `idx_<table>_<col1>_<col2>`. A name longer than the
/// dialect's identifier limit is cut and ends in a stable 8-digit hash of the
/// full name; a name already used on the table (index, primary key or unique
/// constraint, case ignored) gets `_2`, `_3`, ... ClickHouse has no secondary
/// indexes, so it gets a `minmax` data-skipping index instead.
pub fn create_index_sql(dialect: Dialect, table: &Table, columns: &[String]) -> String {
    with_dialect(dialect, |d| {
        let index = Index {
            name: index_name(d, table, columns),
            columns: columns.to_vec(),
            unique: false,
            method: None,
            predicate: None,
        };
        format!("{};", d.fix_create_index(table, &index))
    })
}

/// `DROP INDEX` for index `name` on `table`, in the dialect's form.
pub fn drop_index_sql(dialect: Dialect, table: &QualifiedName, name: &str) -> String {
    with_dialect(dialect, |d| format!("{};", d.drop_index(table, name)))
}

fn with_dialect<R>(dialect: Dialect, f: impl FnOnce(&dyn SqlDialect) -> R) -> R {
    match dialect {
        Dialect::PostgreSql | Dialect::CockroachDb => {
            f(&postgres::Postgres::new(dialect, &SchemaModel::default()))
        }
        Dialect::MySql | Dialect::MariaDb => f(&mysql::MySql(dialect)),
        Dialect::Sqlite => f(&sqlite::Sqlite),
        Dialect::ClickHouse => f(&clickhouse::ClickHouse),
        Dialect::SqlServer => f(&sqlserver::SqlServer),
        Dialect::Oracle => f(&oracle::Oracle),
    }
}

/// A free `idx_<table>_<columns>` name that fits the dialect's limit.
fn index_name(d: &dyn SqlDialect, table: &Table, columns: &[String]) -> String {
    let base = format!("idx_{}_{}", table.name.name, columns.join("_"));
    let taken: BTreeSet<String> = table
        .indexes
        .iter()
        .map(|i| i.name.as_str())
        .chain(table.primary_key.iter().filter_map(|pk| pk.name.as_deref()))
        .chain(
            table
                .unique_constraints
                .iter()
                .filter_map(|u| u.name.as_deref()),
        )
        .map(str::to_lowercase)
        .collect();
    let fit = |name: String| match d.max_ident_bytes() {
        Some(max) if name.len() > max => {
            let cut = name.floor_char_boundary(max - 9);
            format!("{}_{:08x}", &name[..cut], fnv1a(&name))
        }
        _ => name,
    };
    let mut name = fit(base.clone());
    let mut n = 2;
    while taken.contains(&name.to_lowercase()) {
        name = fit(format!("{base}_{n}"));
        n += 1;
    }
    name
}

/// 32-bit FNV-1a: a short hash that never changes between builds.
fn fnv1a(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

/// Where foreign keys go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FkPlacement {
    /// Inline when the target is already created, else `ALTER TABLE ADD CONSTRAINT`.
    InlineOrAlter,
    /// Always inline (SQLite).
    Inline,
    /// Not supported: written as comments (ClickHouse).
    Comment,
}

/// One dialect's spelling. Default methods give the standard-SQL form.
pub(crate) trait SqlDialect {
    fn dialect(&self) -> Dialect;

    /// Quotes one identifier part.
    fn ident(&self, s: &str) -> String {
        quote_with(s, '"', '"')
    }

    /// A string literal.
    fn string(&self, s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }

    /// `schema.name`, or just `name` when the schema is empty.
    fn table_name(&self, qn: &QualifiedName) -> String {
        if qn.schema.is_empty() {
            self.ident(&qn.name)
        } else {
            format!("{}.{}", self.ident(&qn.schema), self.ident(&qn.name))
        }
    }

    fn fk_placement(&self) -> FkPlacement {
        FkPlacement::InlineOrAlter
    }

    /// Whether `UNIQUE` table constraints exist (else they become comments).
    fn supports_unique(&self) -> bool {
        true
    }

    /// `CREATE SCHEMA` for a non-default schema; `None` when the dialect has none.
    fn create_schema(&self, _schema: &str) -> Option<String> {
        None
    }

    /// Statements that must precede the tables (each a full statement without
    /// `;`): enum and composite types, PostgreSQL sequences.
    fn types(&self, schema: &SchemaModel) -> Vec<String> {
        let mut out = Vec::new();
        for e in schema.enums.values() {
            out.push(comment_line(&format!(
                "enum {} ({}) is not supported by {}; columns use their declared types",
                display_name(&e.name),
                e.values.join(", "),
                self.dialect().display_name()
            )));
        }
        for c in schema.composites.values() {
            out.push(comment_line(&format!(
                "composite type {} is not supported by {}",
                display_name(&c.name),
                self.dialect().display_name()
            )));
        }
        out
    }

    /// One column definition (without trailing comma). `inline_pk` is set when the
    /// dialect asked to declare the primary key on this column (see
    /// [`SqlDialect::inline_pk_column`]).
    fn column(&self, table: &Table, column: &Column, inline_pk: bool) -> String;

    /// A single-column primary key the dialect declares on the column itself.
    fn inline_pk_column<'t>(&self, _table: &'t Table) -> Option<&'t Column> {
        None
    }

    /// Extra table-body lines (e.g. MySQL full-text keys).
    fn extra_table_lines(&self, _table: &Table) -> Vec<String> {
        Vec::new()
    }

    /// Indexes declared in the table body instead of with `CREATE INDEX`.
    fn index_is_inline(&self, _index: &Index) -> bool {
        false
    }

    /// Text after the closing parenthesis of `CREATE TABLE` (before `;`).
    fn table_suffix(&self, _table: &Table) -> String {
        String::new()
    }

    /// Comment statements for a table or view and its columns.
    fn comments(&self, table: &Table) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(c) = &table.comment {
            out.push(comment_line(&format!(
                "{}: {}",
                display_name(&table.name),
                c
            )));
        }
        for col in &table.columns {
            if let Some(c) = &col.comment {
                out.push(comment_line(&format!(
                    "{}.{}: {}",
                    display_name(&table.name),
                    col.name,
                    c
                )));
            }
        }
        out
    }

    /// `CREATE INDEX` statement.
    fn create_index(&self, table: &Table, index: &Index) -> String {
        let mut s = String::from("CREATE ");
        if index.unique {
            s.push_str("UNIQUE ");
        }
        s.push_str(&format!(
            "INDEX {} ON {} ({})",
            self.ident(&index.name),
            self.table_name(&table.name),
            self.index_columns(table, &index.columns)
        ));
        if let Some(p) = &index.predicate {
            s.push_str(&format!(" WHERE {p}"));
        }
        s
    }

    /// The `CREATE INDEX` a fix hint proposes (without `;`).
    fn fix_create_index(&self, table: &Table, index: &Index) -> String {
        self.create_index(table, index)
    }

    /// `DROP INDEX` for index `name` on `table` (without `;`). The standard form
    /// names the index in the table's schema.
    fn drop_index(&self, table: &QualifiedName, name: &str) -> String {
        format!("DROP INDEX {}", self.index_in_schema(table, name))
    }

    /// The longest identifier the dialect accepts, in bytes; `None` when there is
    /// no practical limit.
    fn max_ident_bytes(&self) -> Option<usize> {
        None
    }

    /// `CREATE VIEW` statement.
    fn create_view(&self, view: &Table) -> String {
        let kind = match view.kind {
            TableKind::MaterializedView => "MATERIALIZED VIEW",
            _ => "VIEW",
        };
        let mut s = format!("CREATE {kind} {}", self.table_name(&view.name));
        if !view.columns.is_empty() {
            let cols: Vec<String> = view.columns.iter().map(|c| self.ident(&c.name)).collect();
            s.push_str(&format!(" ({})", cols.join(", ")));
        }
        s.push_str(" AS ");
        s.push_str(view.view_definition.as_deref().unwrap_or("SELECT NULL"));
        s
    }

    /// The `ON DELETE` / `ON UPDATE` actions this dialect can express.
    fn fk_actions(&self, fk: &ForeignKey) -> String {
        let mut s = String::new();
        if let Some(a) = fk_action(fk.on_delete) {
            s.push_str(&format!(" ON DELETE {a}"));
        }
        if let Some(a) = fk_action(fk.on_update) {
            s.push_str(&format!(" ON UPDATE {a}"));
        }
        s
    }

    // ---- shared helpers built on the methods above ----

    /// Index `name` qualified with the schema of `table`.
    fn index_in_schema(&self, table: &QualifiedName, name: &str) -> String {
        self.table_name(&QualifiedName::new(table.schema.clone(), name))
    }

    fn ident_list(&self, names: &[String]) -> String {
        names
            .iter()
            .map(|n| self.ident(n))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Index key entries: plain column names (optionally followed by `DESC`,
    /// `NULLS FIRST|LAST` or an operator class) are quoted; anything else is an
    /// expression and written as is.
    fn index_columns(&self, table: &Table, entries: &[String]) -> String {
        entries
            .iter()
            .map(|e| {
                if table.column(e).is_some() {
                    return self.ident(e);
                }
                if let Some((head, rest)) = e.split_once(' ')
                    && table.column(head).is_some()
                    && is_key_suffix(rest)
                {
                    return format!("{} {rest}", self.ident(head));
                }
                e.clone()
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn constraint_prefix(&self, name: Option<&String>) -> String {
        match name {
            Some(n) => format!("CONSTRAINT {} ", self.ident(n)),
            None => String::new(),
        }
    }

    fn primary_key_clause(&self, table: &Table) -> Option<String> {
        let pk = table.primary_key.as_ref()?;
        Some(format!(
            "{}PRIMARY KEY ({})",
            self.constraint_prefix(pk.name.as_ref()),
            self.ident_list(&pk.columns)
        ))
    }

    fn unique_clause(&self, u: &UniqueConstraint) -> String {
        format!(
            "{}UNIQUE ({})",
            self.constraint_prefix(u.name.as_ref()),
            self.ident_list(&u.columns)
        )
    }

    fn check_clause(&self, c: &CheckConstraint) -> String {
        format!(
            "{}CHECK ({})",
            self.constraint_prefix(c.name.as_ref()),
            c.expression
        )
    }

    fn foreign_key_clause(&self, fk: &ForeignKey) -> String {
        let mut s = format!(
            "{}FOREIGN KEY ({}) REFERENCES {}",
            self.constraint_prefix(fk.name.as_ref()),
            self.ident_list(&fk.columns),
            self.table_name(&fk.referenced_table)
        );
        if !fk.referenced_columns.is_empty() {
            s.push_str(&format!(" ({})", self.ident_list(&fk.referenced_columns)));
        }
        s.push_str(&self.fk_actions(fk));
        s
    }
}

/// `q` + `s` with `close` doubled + `close`.
pub(crate) fn quote_with(s: &str, open: char, close: char) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push(open);
    for c in s.chars() {
        if c == close {
            out.push(close);
        }
        out.push(c);
    }
    out.push(close);
    out
}

/// A `--` comment line; newlines in `text` are flattened so the comment cannot end
/// early.
pub(crate) fn comment_line(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    format!("-- {}", flat.trim_end())
}

/// `COMMENT ON <kind> <table> IS ...` for the table's comment, then one
/// `COMMENT ON COLUMN` per commented column, for dialects that have the statement.
pub(crate) fn comment_on_statements(
    dialect: &impl SqlDialect,
    table: &Table,
    kind: &str,
) -> Vec<String> {
    let name = dialect.table_name(&table.name);
    let mut out = Vec::new();
    if let Some(c) = &table.comment {
        out.push(format!("COMMENT ON {kind} {name} IS {}", dialect.string(c)));
    }
    for col in &table.columns {
        if let Some(c) = &col.comment {
            out.push(format!(
                "COMMENT ON COLUMN {name}.{} IS {}",
                dialect.ident(&col.name),
                dialect.string(c)
            ));
        }
    }
    out
}

/// Human-readable name for comments.
pub(crate) fn display_name(qn: &QualifiedName) -> String {
    if qn.schema.is_empty() {
        qn.name.clone()
    } else {
        format!("{}.{}", qn.schema, qn.name)
    }
}

fn is_key_suffix(rest: &str) -> bool {
    let upper = rest.to_ascii_uppercase();
    let mut words = upper.split_whitespace().peekable();
    // Optional operator class (one word that is not a sort keyword).
    if let Some(w) = words.peek()
        && !matches!(*w, "ASC" | "DESC" | "NULLS")
    {
        if !w
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        {
            return false;
        }
        words.next();
    }
    let rest: Vec<&str> = words.collect();
    matches!(
        rest.as_slice(),
        [] | ["ASC"]
            | ["DESC"]
            | ["NULLS", "FIRST" | "LAST"]
            | ["ASC" | "DESC", "NULLS", "FIRST" | "LAST"]
    )
}

pub(crate) fn fk_action(a: FkAction) -> Option<&'static str> {
    match a {
        FkAction::NoAction => None,
        FkAction::Restrict => Some("RESTRICT"),
        FkAction::Cascade => Some("CASCADE"),
        FkAction::SetNull => Some("SET NULL"),
        FkAction::SetDefault => Some("SET DEFAULT"),
    }
}

/// Deterministic topological order of `nodes` given `deps[n]` (nodes `n` depends
/// on): among ready nodes the smallest comes first; on a cycle the smallest
/// remaining node is taken.
fn topo_order<'a>(
    nodes: &[&'a QualifiedName],
    deps: &BTreeMap<&'a QualifiedName, BTreeSet<&'a QualifiedName>>,
) -> Vec<&'a QualifiedName> {
    let mut remaining: BTreeSet<&QualifiedName> = nodes.iter().copied().collect();
    let mut done: BTreeSet<&QualifiedName> = BTreeSet::new();
    let mut out = Vec::with_capacity(nodes.len());
    while !remaining.is_empty() {
        let ready = remaining.iter().copied().find(|n| {
            deps.get(n)
                .is_none_or(|d| d.iter().all(|x| done.contains(x) || !remaining.contains(x)))
        });
        let next = match ready {
            Some(n) => n,
            None => match remaining.iter().next() {
                Some(n) => *n,
                None => break,
            },
        };
        remaining.remove(next);
        done.insert(next);
        out.push(next);
    }
    out
}

/// Whether `text` mentions `name` as a whole word (identifier characters around it
/// don't count).
fn mentions(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let is_ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    text.match_indices(name).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + name.len()..].chars().next();
        !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
    })
}

fn generate(d: &dyn SqlDialect, schema: &SchemaModel) -> String {
    let mut out = String::new();
    let mut emit = |stmt: String| {
        out.push_str(&stmt);
        if !stmt.is_empty() && !stmt.starts_with("--") {
            out.push(';');
        }
        out.push('\n');
    };
    let dialect = d.dialect();

    // Header (no timestamps: output must be deterministic).
    emit(comment_line(&format!(
        "Generated by SchemaHouse for {}.",
        dialect.display_name()
    )));

    // 1. Schemas and types.
    let mut section = Vec::new();
    let default_schema = dialect.default_schema().unwrap_or("");
    for s in &schema.schemas {
        if !s.is_empty()
            && s != default_schema
            && let Some(stmt) = d.create_schema(s)
        {
            section.push(stmt);
        }
    }
    section.extend(d.types(schema));
    let mut sections = vec![section];

    // 2. Tables in dependency order.
    let tables: Vec<&Table> = schema
        .tables
        .values()
        .filter(|t| t.kind == TableKind::Table)
        .collect();
    let names: Vec<&QualifiedName> = tables.iter().map(|t| &t.name).collect();
    let mut deps: BTreeMap<&QualifiedName, BTreeSet<&QualifiedName>> = BTreeMap::new();
    for t in &tables {
        let set = deps.entry(&t.name).or_default();
        for fk in &t.foreign_keys {
            if fk.referenced_table != t.name {
                set.insert(&fk.referenced_table);
            }
        }
    }
    let order = topo_order(&names, &deps);
    let mut created: BTreeSet<&QualifiedName> = BTreeSet::new();
    let mut deferred: Vec<(&Table, &ForeignKey)> = Vec::new();
    let mut fk_comments: Vec<String> = Vec::new();
    for qn in &order {
        let Some(t) = schema.tables.get(*qn) else {
            continue;
        };
        created.insert(&t.name);
        let mut lines: Vec<String> = Vec::new();
        let inline_pk = d.inline_pk_column(t);
        for c in &t.columns {
            let is_inline_pk = inline_pk.is_some_and(|p| p.name == c.name);
            lines.push(d.column(t, c, is_inline_pk));
        }
        if inline_pk.is_none()
            && let Some(pk) = d.primary_key_clause(t)
        {
            lines.push(pk);
        }
        for u in &t.unique_constraints {
            if d.supports_unique() {
                lines.push(d.unique_clause(u));
            } else {
                fk_comments.push(comment_line(&format!(
                    "{}: {} (not supported by {})",
                    display_name(&t.name),
                    d.unique_clause(u),
                    dialect.display_name()
                )));
            }
        }
        for c in &t.check_constraints {
            lines.push(d.check_clause(c));
        }
        lines.extend(d.extra_table_lines(t));
        for fk in &t.foreign_keys {
            match d.fk_placement() {
                FkPlacement::Inline => lines.push(d.foreign_key_clause(fk)),
                FkPlacement::InlineOrAlter => {
                    let target_exists = fk.referenced_table == t.name
                        || created.contains(&fk.referenced_table)
                        || !schema.tables.contains_key(&fk.referenced_table);
                    if target_exists {
                        lines.push(d.foreign_key_clause(fk));
                    } else {
                        deferred.push((t, fk));
                    }
                }
                FkPlacement::Comment => fk_comments.push(comment_line(&format!(
                    "{}: {} (foreign keys are not supported by {})",
                    display_name(&t.name),
                    d.foreign_key_clause(fk),
                    dialect.display_name()
                ))),
            }
        }
        let mut stmt = format!("CREATE TABLE {} (\n", d.table_name(&t.name));
        stmt.push_str(
            &lines
                .iter()
                .map(|l| format!("  {l}"))
                .collect::<Vec<_>>()
                .join(",\n"),
        );
        stmt.push_str("\n)");
        stmt.push_str(&d.table_suffix(t));
        let mut section = vec![stmt];
        section.extend(d.comments(t));
        sections.push(section);
    }

    // 3. Indexes.
    let mut section = Vec::new();
    for qn in &order {
        let Some(t) = schema.tables.get(*qn) else {
            continue;
        };
        for index in t.indexes.iter().filter(|i| !d.index_is_inline(i)) {
            section.push(d.create_index(t, index));
        }
    }
    // Indexes on materialized views follow the views (section 5).
    sections.push(section);

    // 4. Deferred foreign keys.
    let mut section: Vec<String> = deferred
        .iter()
        .map(|(t, fk)| {
            format!(
                "ALTER TABLE {} ADD {}",
                d.table_name(&t.name),
                d.foreign_key_clause(fk)
            )
        })
        .collect();
    section.extend(fk_comments);
    sections.push(section);

    // 5. Views.
    let views: Vec<&Table> = schema.tables.values().filter(|t| t.is_view()).collect();
    let view_names: Vec<&QualifiedName> = views.iter().map(|v| &v.name).collect();
    let mut view_deps: BTreeMap<&QualifiedName, BTreeSet<&QualifiedName>> = BTreeMap::new();
    for v in &views {
        let text = v.view_definition.as_deref().unwrap_or("");
        let set: BTreeSet<&QualifiedName> = view_names
            .iter()
            .copied()
            .filter(|other| **other != v.name && mentions(text, &other.name))
            .collect();
        view_deps.insert(&v.name, set);
    }
    for qn in topo_order(&view_names, &view_deps) {
        let Some(v) = schema.tables.get(qn) else {
            continue;
        };
        let mut section = vec![d.create_view(v)];
        section.extend(d.comments(v));
        for index in v.indexes.iter().filter(|i| !d.index_is_inline(i)) {
            section.push(d.create_index(v, index));
        }
        sections.push(section);
    }

    // 6. Objects the model does not represent.
    let section: Vec<String> = schema
        .unrepresented
        .iter()
        .map(|u| {
            let mut text = format!("not exported: {} ", u.kind);
            if !u.schema.is_empty() {
                text.push_str(&u.schema);
                text.push('.');
            }
            text.push_str(&u.name);
            if let Some(t) = &u.table {
                text.push_str(&format!(" on {}", display_name(t)));
            }
            comment_line(&text)
        })
        .collect();
    sections.push(section);

    for section in sections.into_iter().filter(|s| !s.is_empty()) {
        emit(String::new());
        for stmt in section {
            emit(stmt);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_suffixes() {
        assert!(is_key_suffix("DESC"));
        assert!(is_key_suffix("NULLS LAST"));
        assert!(is_key_suffix("text_pattern_ops"));
        assert!(is_key_suffix("text_pattern_ops DESC NULLS FIRST"));
        assert!(!is_key_suffix("+ 1"));
        assert!(!is_key_suffix("DESC extra"));
    }

    #[test]
    fn mentions_whole_words_only() {
        assert!(mentions("SELECT * FROM v1", "v1"));
        assert!(!mentions("SELECT * FROM v10", "v1"));
        assert!(!mentions("SELECT * FROM xv1", "v1"));
    }

    #[test]
    fn comments_cannot_break_out() {
        assert_eq!(comment_line("a\nDROP TABLE x"), "-- a DROP TABLE x");
    }
}
