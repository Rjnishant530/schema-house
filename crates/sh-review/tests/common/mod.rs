//! Fixtures shared by the review tests.
#![allow(dead_code)]

use sh_model::{
    Column, DiagramDoc, Dialect, ForeignKey, Provenance, QualifiedName, SchemaModel, Snapshot,
    SourceKind, Table, TableLayout,
};
use sh_review::{BaseLabel, BaseMode, HeadLabel, Notice, Review, ReviewHeader, ReviewInput};

pub fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

pub fn fk(column: &str, target: QualifiedName) -> ForeignKey {
    ForeignKey {
        name: None,
        columns: vec![column.into()],
        referenced_table: target,
        referenced_columns: vec!["id".into()],
        on_delete: Default::default(),
        on_update: Default::default(),
    }
}

/// `id` plus the given columns (all `text`), and a foreign key per
/// `(column, target)`; the FK columns are added when missing.
pub fn table_in(name: QualifiedName, columns: &[&str], refs: &[(&str, &str)]) -> Table {
    let mut t = Table::new(name);
    t.columns.push(Column::new("id", "bigint"));
    for c in columns {
        t.columns.push(Column::new(*c, "text"));
    }
    for (c, target) in refs {
        if t.column(c).is_none() {
            t.columns.push(Column::new(*c, "bigint"));
        }
        t.foreign_keys.push(fk(c, qn(target)));
    }
    t
}

pub fn table(name: &str, columns: &[&str], refs: &[(&str, &str)]) -> Table {
    table_in(qn(name), columns, refs)
}

pub fn schema_of(tables: Vec<Table>) -> SchemaModel {
    let mut s = SchemaModel::new();
    for t in tables {
        s.insert_table(t);
    }
    s
}

pub fn provenance(executed: bool) -> Provenance {
    Provenance {
        executed,
        source: if executed {
            SourceKind::Database
        } else {
            SourceKind::MigrationReplay
        },
        dialect: Dialect::PostgreSql,
        image_digest: None,
        introspector_version: "pg-1".into(),
        context_fingerprint: None,
    }
}

pub fn snapshot(schema: SchemaModel) -> Snapshot {
    Snapshot {
        provenance: provenance(true),
        built_from: Vec::new(),
        schema,
    }
}

/// Every table of `schema` on a grid, 1,000 units apart.
pub fn grid_doc(schema: &SchemaModel) -> DiagramDoc {
    let mut d = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    for (i, q) in schema.tables.keys().enumerate() {
        d.tables.insert(
            q.clone(),
            TableLayout::at((i % 10) as i32 * 1000, (i / 10) as i32 * 1000),
        );
    }
    d
}

pub fn header() -> ReviewHeader {
    ReviewHeader {
        base: BaseLabel {
            label: "main".into(),
            commit: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".into(),
            mode: BaseMode::MergeBase,
            is_head: false,
        },
        head: HeadLabel {
            branch: Some("feature/audit".into()),
            commit: Some("ffeeddccbbaa99887766554433221100ffeeddcc".into()),
        },
    }
}

pub struct Case {
    pub base: Snapshot,
    pub base_doc: Option<DiagramDoc>,
    pub head: Snapshot,
    pub head_doc: DiagramDoc,
    pub renames: Vec<(QualifiedName, QualifiedName)>,
    pub header: ReviewHeader,
    pub notices: Vec<Notice>,
}

impl Case {
    pub fn new(base: SchemaModel, head: SchemaModel) -> Case {
        let base_doc = Some(grid_doc(&base));
        let head_doc = grid_doc(&head);
        Case {
            base: snapshot(base),
            base_doc,
            head: snapshot(head),
            head_doc,
            renames: Vec::new(),
            header: header(),
            notices: Vec::new(),
        }
    }

    pub fn review(&self) -> Review {
        Review::new(ReviewInput {
            base: &self.base,
            base_doc: self.base_doc.as_ref(),
            head: &self.head,
            head_doc: &self.head_doc,
            explicit_renames: &self.renames,
            header: self.header.clone(),
            notices: self.notices.clone(),
        })
    }
}

/// Base: `users`, `legacy_sessions → users`. Head: `accounts` (explicitly
/// renamed from `users`), `audit_log → accounts`.
pub fn ae2() -> Case {
    let base = schema_of(vec![
        table("users", &["email"], &[]),
        table("legacy_sessions", &[], &[("user_id", "users")]),
    ]);
    let head = schema_of(vec![
        table("accounts", &["email"], &[]),
        table("audit_log", &[], &[("account_id", "accounts")]),
    ]);
    let mut c = Case::new(base, head);
    let mut base_doc = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    base_doc.tables.insert(qn("users"), TableLayout::at(0, 0));
    base_doc
        .tables
        .insert(qn("legacy_sessions"), TableLayout::at(600, 0));
    c.base_doc = Some(base_doc);
    let mut head_doc = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    head_doc
        .tables
        .insert(qn("accounts"), TableLayout::at(0, 0));
    head_doc
        .tables
        .insert(qn("audit_log"), TableLayout::at(0, 400));
    c.head_doc = head_doc;
    c.renames = vec![(qn("users"), qn("accounts"))];
    c
}
