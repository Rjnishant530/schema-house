//! Deterministic DBML output (U2, KTD3).
//!
//! Order: `Project`, enums, tables (by [`QualifiedName`]), refs,
//! `TableGroup`s (only with a [`DiagramDoc`]), then one comment section for
//! everything DBML cannot represent. LF line endings, one trailing newline.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use sh_model::limits::is_valid_color;
use sh_model::{
    DiagramDoc, Dialect, ForeignKey, Identity, QualifiedName, SchemaModel, Table, UniqueConstraint,
};

use crate::mapping::{
    DESC_SUFFIX, INDEX_TYPES, IndexPart, database_type_for, default_index_name, default_schema,
    fk_action_word, is_number, sql_string_content,
};

/// Words quoted even though they are plain identifiers, so a column or
/// table named after a DBML keyword can never be misread.
const RESERVED: [&str; 22] = [
    "as",
    "checks",
    "constraints",
    "default",
    "enum",
    "false",
    "increment",
    "indexes",
    "not",
    "note",
    "null",
    "pk",
    "primary",
    "project",
    "records",
    "ref",
    "reuse",
    "table",
    "tablegroup",
    "true",
    "unique",
    "use",
];

/// Writes `schema` as DBML for `dialect`.
///
/// With `layout`, table colours become `headercolor`, areas become
/// `TableGroup`s and table layout notes become table `Note`s (or `//`
/// lines, when the table also has a comment); without it the output is
/// schema only. `project_name` names the `Project` block. The same input
/// always gives byte-identical output.
pub fn emit(
    schema: &SchemaModel,
    dialect: Dialect,
    layout: Option<&DiagramDoc>,
    project_name: Option<&str>,
) -> String {
    let schema = schema.normalized();
    let e = Emitter {
        schema: &schema,
        dialect,
        layout,
    };
    let mut blocks: Vec<String> = Vec::new();

    let mut project = String::from("Project ");
    if let Some(name) = project_name {
        project.push_str(&ident(name));
        project.push(' ');
    }
    let _ = write!(
        project,
        "{{\n  database_type: {}\n}}\n",
        string(database_type_for(dialect))
    );
    blocks.push(project);

    for ty in schema.enums.values() {
        let mut b = format!("enum {} {{\n", e.name(&ty.name));
        for v in &ty.values {
            let _ = writeln!(b, "  {}", ident(v));
        }
        b.push_str("}\n");
        blocks.push(b);
    }

    for table in schema.tables.values().filter(|t| !t.is_view()) {
        blocks.push(e.table(table));
    }

    let mut refs = String::new();
    for table in schema.tables.values().filter(|t| !t.is_view()) {
        for fk in &table.foreign_keys {
            refs.push_str(&e.fk(table, fk));
        }
    }
    if !refs.is_empty() {
        blocks.push(refs);
    }

    if let Some(doc) = layout {
        blocks.extend(e.groups(doc));
    }

    let rest = e.unrepresentable();
    if !rest.is_empty() {
        blocks.push(rest);
    }

    blocks.join("\n")
}

struct Emitter<'a> {
    schema: &'a SchemaModel,
    dialect: Dialect,
    layout: Option<&'a DiagramDoc>,
}

impl Emitter<'_> {
    /// `schema.name`, leaving out the dialect's default schema.
    fn name(&self, key: &QualifiedName) -> String {
        if key.schema == default_schema(self.dialect) || !self.dialect.uses_schemas() {
            ident(&key.name)
        } else {
            format!("{}.{}", ident(&key.schema), ident(&key.name))
        }
    }

    fn table(&self, table: &Table) -> String {
        let layout = self.layout.and_then(|d| d.tables.get(&table.name));
        let mut b = format!("Table {}", self.name(&table.name));
        if let Some(color) = layout
            .and_then(|l| l.color.as_deref())
            .filter(|c| is_valid_color(c))
        {
            let _ = write!(b, " [headercolor: {color}]");
        }
        b.push_str(" {\n");

        let single_pk = table
            .primary_key
            .as_ref()
            .filter(|pk| pk.name.is_none() && pk.columns.len() == 1)
            .map(|pk| pk.columns[0].as_str());
        let single_unique: Vec<&UniqueConstraint> = table
            .unique_constraints
            .iter()
            .filter(|u| u.columns.len() == 1)
            .collect();

        for col in &table.columns {
            let mut settings: Vec<String> = Vec::new();
            let mut comments: Vec<String> = Vec::new();
            if single_pk == Some(col.name.as_str()) {
                settings.push("pk".into());
            }
            if !col.nullable {
                settings.push("not null".into());
            } else if table.is_primary_key_column(&col.name) {
                settings.push("null".into());
            }
            let uniques: Vec<&&UniqueConstraint> = single_unique
                .iter()
                .filter(|u| u.columns[0] == col.name)
                .collect();
            if !uniques.is_empty() {
                settings.push("unique".into());
                for name in uniques.iter().filter_map(|u| u.name.as_deref()) {
                    comments.push(format!("unique constraint: {}", one_line(name)));
                }
            }
            if let Some(identity) = col.identity {
                settings.push("increment".into());
                if identity == Identity::Always {
                    comments.push("identity: always".into());
                }
            }
            if let Some(d) = &col.default {
                settings.push(format!("default: {}", default_value(d)));
            }
            if let Some(c) = &col.comment {
                settings.push(format!("note: {}", string(c)));
            }
            if let Some(g) = &col.generated {
                comments.push(format!("generated: {}", one_line(g)));
            }
            let _ = write!(b, "  {} {}", ident(&col.name), data_type(&col.data_type));
            if !settings.is_empty() {
                let _ = write!(b, " [{}]", settings.join(", "));
            }
            if !comments.is_empty() {
                let _ = write!(b, " // {}", comments.join("; "));
            }
            b.push('\n');
        }

        let layout_note = layout.and_then(|l| l.note.as_deref());
        match (table.comment.as_deref(), layout_note) {
            (Some(c), Some(n)) => {
                b.push('\n');
                for line in n.lines() {
                    let _ = writeln!(b, "  // note: {line}");
                }
                let _ = writeln!(b, "  Note: {}", string(c));
            }
            (Some(c), None) | (None, Some(c)) => {
                let _ = write!(b, "\n  Note: {}\n", string(c));
            }
            (None, None) => {}
        }

        let indexes = self.indexes(table);
        if !indexes.is_empty() {
            let _ = write!(b, "\n  indexes {{\n{indexes}  }}\n");
        }
        if !table.check_constraints.is_empty() {
            b.push_str("\n  checks {\n");
            for c in &table.check_constraints {
                let _ = write!(b, "    {}", expr(&c.expression));
                if let Some(n) = &c.name {
                    let _ = write!(b, " [name: {}]", string(n));
                }
                b.push('\n');
            }
            b.push_str("  }\n");
        }
        b.push_str("}\n");
        b
    }

    fn indexes(&self, table: &Table) -> String {
        let mut b = String::new();
        let cols = |columns: &[String]| -> String {
            columns
                .iter()
                .map(|c| ident(c))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if let Some(pk) = table
            .primary_key
            .as_ref()
            .filter(|pk| pk.name.is_some() || pk.columns.len() != 1)
        {
            let _ = write!(b, "    ({}) [pk", cols(&pk.columns));
            if let Some(n) = &pk.name {
                let _ = write!(b, ", name: {}", string(n));
            }
            b.push_str("]\n");
        }
        for u in table
            .unique_constraints
            .iter()
            .filter(|u| u.columns.len() > 1)
        {
            let name = u.name.clone().unwrap_or_else(|| {
                let parts: Vec<IndexPart<'_>> =
                    u.columns.iter().map(|c| IndexPart::Column(c)).collect();
                default_index_name(&table.name.name, &parts)
            });
            let _ = writeln!(
                b,
                "    ({}) [unique, name: {}]",
                cols(&u.columns),
                string(&name)
            );
        }
        for index in &table.indexes {
            let mut lost = Vec::new();
            if let Some(m) = &index.method
                && !INDEX_TYPES.contains(&m.as_str())
            {
                lost.push(format!("using {}", one_line(m)));
            }
            if let Some(p) = &index.predicate {
                lost.push(format!("where {}", one_line(p)));
            }
            if !lost.is_empty() {
                let _ = writeln!(
                    b,
                    "    // index {}: {}",
                    one_line(&index.name),
                    lost.join("; ")
                );
            }
            let mut needs_parens = index.columns.len() != 1;
            let parts: Vec<String> = index
                .columns
                .iter()
                .map(|c| {
                    if table.column(c).is_some() {
                        ident(c)
                    } else if let Some(base) = c.strip_suffix(DESC_SUFFIX)
                        && table.column(base).is_some()
                    {
                        needs_parens = true;
                        format!("{} [desc]", ident(base))
                    } else {
                        expr(c)
                    }
                })
                .collect();
            let spec = if needs_parens {
                format!("({})", parts.join(", "))
            } else {
                parts.join("")
            };
            let mut settings = Vec::new();
            if index.unique {
                settings.push("unique".to_owned());
            }
            settings.push(format!("name: {}", string(&index.name)));
            if let Some(m) = &index.method
                && INDEX_TYPES.contains(&m.as_str())
            {
                settings.push(format!("type: {m}"));
            }
            let _ = writeln!(b, "    {spec} [{}]", settings.join(", "));
        }
        b
    }

    /// Whether `fk` can be written as a `Ref` that parses back.
    fn fk_is_representable(&self, table: &Table, fk: &ForeignKey) -> bool {
        let Some(target) = self.schema.tables.get(&fk.referenced_table) else {
            return false;
        };
        !target.is_view()
            && !fk.columns.is_empty()
            && fk.columns.len() == fk.referenced_columns.len()
            && fk.columns.iter().all(|c| table.column(c).is_some())
            && fk
                .referenced_columns
                .iter()
                .all(|c| target.column(c).is_some())
    }

    fn endpoint(&self, table: &QualifiedName, columns: &[String]) -> String {
        let t = self.name(table);
        if columns.len() == 1 {
            format!("{t}.{}", ident(&columns[0]))
        } else {
            let cols: Vec<String> = columns.iter().map(|c| ident(c)).collect();
            format!("{t}.({})", cols.join(", "))
        }
    }

    fn fk(&self, table: &Table, fk: &ForeignKey) -> String {
        let body = format!(
            "{} > {}",
            self.endpoint(&table.name, &fk.columns),
            self.endpoint(&fk.referenced_table, &fk.referenced_columns)
        );
        if !self.fk_is_representable(table, fk) {
            return format!(
                "// Ref (target table or columns not in the diagram): {}\n",
                one_line(&body)
            );
        }
        let mut out = String::from("Ref");
        if let Some(n) = &fk.name {
            out.push(' ');
            out.push_str(&ident(n));
        }
        let _ = write!(out, ": {body}");
        let mut settings = Vec::new();
        if fk.on_delete != Default::default() {
            settings.push(format!("delete: {}", fk_action_word(fk.on_delete)));
        }
        if fk.on_update != Default::default() {
            settings.push(format!("update: {}", fk_action_word(fk.on_update)));
        }
        if !settings.is_empty() {
            let _ = write!(out, " [{}]", settings.join(", "));
        }
        out.push('\n');
        out
    }

    fn groups(&self, doc: &DiagramDoc) -> Vec<String> {
        let mut out = Vec::new();
        let mut used = BTreeSet::new();
        for (id, area) in &doc.areas {
            let members: Vec<&QualifiedName> = self
                .schema
                .tables
                .values()
                .filter(|t| !t.is_view())
                .map(|t| &t.name)
                .filter(|k| {
                    doc.tables
                        .get(*k)
                        .is_some_and(|l| l.area.as_deref() == Some(id.as_str()))
                })
                .collect();
            let label = if area.label.trim().is_empty() {
                id.clone()
            } else {
                area.label.clone()
            };
            if members.is_empty() {
                out.push(format!("// area without tables: {}\n", one_line(&label)));
                continue;
            }
            let name = if used.contains(&label) {
                format!("{label} ({id})")
            } else {
                label
            };
            used.insert(name.clone());
            let mut b = format!("TableGroup {}", ident(&name));
            if let Some(c) = area.color.as_deref().filter(|c| is_valid_color(c)) {
                let _ = write!(b, " [color: {c}]");
            }
            b.push_str(" {\n");
            for m in members {
                let _ = writeln!(b, "  {}", self.name(m));
            }
            b.push_str("}\n");
            out.push(b);
        }
        out
    }

    /// The `//` section for views, composite types, unrepresented objects
    /// and schemas without tables (R10).
    fn unrepresentable(&self) -> String {
        let mut b = String::new();
        for view in self.schema.tables.values().filter(|t| t.is_view()) {
            let kind = match view.kind {
                sh_model::TableKind::MaterializedView => "materialized view",
                _ => "view",
            };
            let _ = writeln!(b, "// {kind} {}", one_line(&self.name(&view.name)));
            if let Some(c) = &view.comment {
                let _ = writeln!(b, "//   note: {}", one_line(c));
            }
            for col in &view.columns {
                let _ = writeln!(
                    b,
                    "//   column {} {}",
                    one_line(&col.name),
                    one_line(&col.data_type)
                );
            }
            if let Some(def) = &view.view_definition {
                for line in def.lines() {
                    let _ = writeln!(b, "//   {line}");
                }
            }
        }
        for ty in self.schema.composites.values() {
            let fields: Vec<String> = ty
                .fields
                .iter()
                .map(|f| format!("{} {}", f.name, f.data_type))
                .collect();
            let _ = writeln!(
                b,
                "// composite type {} ({})",
                one_line(&self.name(&ty.name)),
                one_line(&fields.join(", "))
            );
        }
        for o in &self.schema.unrepresented {
            let mut line = format!("// {} ", one_line(&o.kind));
            if o.schema.is_empty() {
                line.push_str(&one_line(&o.name));
            } else {
                let _ = write!(line, "{}.{}", one_line(&o.schema), one_line(&o.name));
            }
            if let Some(t) = &o.table {
                let _ = write!(line, " on {}", one_line(&self.name(t)));
            }
            if let Some(d) = &o.detail {
                let _ = write!(line, ": {}", one_line(d));
            }
            b.push_str(&line);
            b.push('\n');
        }
        let used: BTreeSet<&str> = self
            .schema
            .tables
            .keys()
            .chain(self.schema.enums.keys())
            .chain(self.schema.composites.keys())
            .map(|k| k.schema.as_str())
            .collect();
        for s in &self.schema.schemas {
            if !s.is_empty() && !used.contains(s.as_str()) && self.dialect.uses_schemas() {
                let _ = writeln!(b, "// schema {}", one_line(s));
            }
        }
        if b.is_empty() {
            return b;
        }
        format!("// Not representable in DBML:\n{b}")
    }
}

/// Collapses line breaks so text fits in one `//` comment line.
fn one_line(s: &str) -> String {
    s.replace("\r\n", " ").replace(['\n', '\r'], " ")
}

/// A bare identifier when it is one and not a keyword, else `"quoted"`.
pub(crate) fn ident(s: &str) -> String {
    let bare = s
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !RESERVED.contains(&s.to_ascii_lowercase().as_str());
    if bare { s.to_owned() } else { double_quoted(s) }
}

/// A column type: bare when the parser reads it back verbatim (a word,
/// an optional `.word`, one simple `( ... )` group and `[]` suffixes), else
/// `"quoted"`.
fn data_type(s: &str) -> String {
    if is_bare_type(s) {
        s.to_owned()
    } else {
        double_quoted(s)
    }
}

/// `"s"`, with `\` and `"` escaped.
fn double_quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn is_bare_type(s: &str) -> bool {
    fn word(s: &str) -> usize {
        let mut chars = s.char_indices();
        match chars.next() {
            Some((_, c)) if c.is_ascii_alphabetic() || c == '_' => {}
            _ => return 0,
        }
        chars
            .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_' || *c == '$'))
            .map_or(s.len(), |(i, _)| i)
    }
    let mut rest = s;
    let n = word(rest);
    if n == 0 {
        return false;
    }
    rest = &rest[n..];
    if let Some(after) = rest.strip_prefix('.') {
        let n = word(after);
        if n == 0 {
            return false;
        }
        rest = &after[n..];
    }
    if let Some(after) = rest.strip_prefix('(') {
        let Some(close) = after.find(')') else {
            return false;
        };
        let inner = &after[..close];
        if !inner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ' ' | ','))
        {
            return false;
        }
        rest = &after[close + 1..];
    }
    while let Some(after) = rest.strip_prefix("[]") {
        rest = after;
    }
    rest.is_empty()
}

/// A DBML string: `'...'`, or `'''...'''` when it spans lines.
pub(crate) fn string(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('\'', "\\'");
    if s.contains('\n') {
        // Text right after the opening quotes is kept verbatim on parse;
        // text starting with a blank line needs the block form.
        let first_blank = s.split('\n').next().is_some_and(|l| l.trim().is_empty());
        if first_blank {
            format!("'''\n{escaped}'''")
        } else {
            format!("'''{escaped}'''")
        }
    } else {
        format!("'{escaped}'")
    }
}

/// A DBML backtick expression.
pub(crate) fn expr(s: &str) -> String {
    format!("`{}`", s.replace('\\', "\\\\").replace('`', "\\`"))
}

/// A column default: number, string, `true` / `false` / `null`, otherwise
/// an expression.
fn default_value(d: &str) -> String {
    if is_number(d) || matches!(d, "true" | "false" | "null") {
        d.to_owned()
    } else if let Some(text) = sql_string_content(d) {
        string(&text)
    } else {
        expr(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_quoted_when_needed() {
        assert_eq!(ident("users"), "users");
        assert_eq!(ident("_x1"), "_x1");
        assert_eq!(ident("Note"), "\"Note\"");
        assert_eq!(ident("a b"), "\"a b\"");
        assert_eq!(ident("1a"), "\"1a\"");
        assert_eq!(ident("é"), "\"é\"");
        assert_eq!(ident("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(ident(""), "\"\"");
    }

    #[test]
    fn types_are_bare_only_when_they_read_back_verbatim() {
        for bare in [
            "int",
            "varchar(255)",
            "NUMERIC(12,2)",
            "numeric(12, 2)",
            "text[]",
            "int[][]",
            "billing.currency",
            "Nullable(String)",
        ] {
            assert!(is_bare_type(bare), "{bare}");
        }
        for quoted in [
            "INT UNSIGNED",
            "double precision",
            "Enum8('a' = 1)",
            "a.b.c",
            "x(",
            "(1)",
            "",
            "int)",
            "dé",
            "Array(Nullable(String))",
        ] {
            assert!(!is_bare_type(quoted), "{quoted}");
        }
    }

    #[test]
    fn strings_and_expressions_are_escaped() {
        assert_eq!(string("it's"), "'it\\'s'");
        assert_eq!(string("a\\b"), "'a\\\\b'");
        assert_eq!(string("a\nb"), "'''a\nb'''");
        assert_eq!(string("\nb"), "'''\n\nb'''");
        assert_eq!(expr("a`b\\"), "`a\\`b\\\\`");
    }

    #[test]
    fn defaults_pick_the_matching_value_kind() {
        assert_eq!(default_value("12"), "12");
        assert_eq!(default_value("-1.5"), "-1.5");
        assert_eq!(default_value("'x'"), "'x'");
        assert_eq!(default_value("'it''s'"), "'it\\'s'");
        assert_eq!(default_value("true"), "true");
        assert_eq!(default_value("TRUE"), "`TRUE`");
        assert_eq!(default_value("now()"), "`now()`");
        assert_eq!(default_value("'{}'::jsonb"), "`'{}'::jsonb`");
    }
}
