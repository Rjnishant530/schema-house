//! The authored diagram document, `schemahouse.toml` (KTD6, KTD7).
//!
//! See [`crate::toml_io`] for the on-disk shape. Coordinates are integers in
//! canvas units and are clamped to [`crate::limits::COORD_MIN`] ..=
//! [`crate::limits::COORD_MAX`] on load and on write.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::dialect::Dialect;
use crate::ident::QualifiedName;

/// Everything the developer authored about a diagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagramDoc {
    /// `[source]`: where the schema comes from.
    pub source: SourceConfig,
    /// `[lint.rules."<id>"]`: project lint settings (schema-lint plan KTD4,
    /// KTD5).
    pub lint: LintSettings,
    /// `[schemas."<name>"]`: per-schema settings (hidden flag).
    pub schemas: BTreeMap<String, SchemaLayout>,
    /// `[tables."<schema>"."<name>"]`: per-table layout and annotations.
    pub tables: BTreeMap<QualifiedName, TableLayout>,
    /// `[areas."<id>"]`: labelled rectangles grouping tables.
    pub areas: BTreeMap<String, Area>,
    /// `[notes."<id>"]`: free-standing sticky notes.
    pub notes: BTreeMap<String, Note>,
    /// `[viewpoints."<id>"]`: named table subsets with their own positions
    /// (focus-views plan KTD4). Keyed by a stable id that never changes
    /// ([`crate::viewpoint::new_id`]).
    pub viewpoints: BTreeMap<String, Viewpoint>,
}

impl DiagramDoc {
    /// An empty document for `adapter` (e.g. `"dbmate"`).
    pub fn new(adapter: impl Into<String>, dialect: Option<Dialect>) -> Self {
        DiagramDoc {
            source: SourceConfig {
                adapter: adapter.into(),
                dialect,
                image: None,
                ddl: None,
                dbml: None,
            },
            lint: LintSettings::default(),
            schemas: BTreeMap::new(),
            tables: BTreeMap::new(),
            areas: BTreeMap::new(),
            notes: BTreeMap::new(),
            viewpoints: BTreeMap::new(),
        }
    }

    pub fn table(&self, name: &QualifiedName) -> Option<&TableLayout> {
        self.tables.get(name)
    }

    /// Whether `name` is hidden, either itself or through its schema.
    pub fn is_hidden(&self, name: &QualifiedName) -> bool {
        self.tables.get(name).is_some_and(|t| t.hidden)
            || self.schemas.get(&name.schema).is_some_and(|s| s.hidden)
    }

    /// Whether lint rule `rule` runs for this project (not switched off).
    pub fn rule_enabled(&self, rule: &str) -> bool {
        !self.lint.disabled_rules.contains(rule)
    }

    /// Serializes to the canonical TOML text. See [`crate::toml_io`].
    pub fn to_toml_string(&self) -> String {
        crate::toml_io::to_toml_string(self)
    }

    /// Parses and validates TOML text (CRLF accepted). See [`crate::toml_io`].
    pub fn from_toml_str(text: &str) -> crate::Result<DiagramDoc> {
        crate::toml_io::from_toml_str(text)
    }

    /// Reads TOML text for display, skipping keys this build does not know
    /// (KTD1). See [`crate::toml_io::from_toml_str_lenient`].
    pub fn from_toml_str_lenient(text: &str) -> crate::Result<crate::Lenient<DiagramDoc>> {
        crate::toml_io::from_toml_str_lenient(text)
    }
}

/// `[source]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceConfig {
    /// Migration adapter id (`dbmate`, `plain-sql`, ...).
    pub adapter: String,
    /// The project's dialect; `None` until it has been resolved.
    pub dialect: Option<Dialect>,
    /// Container image override (trust-gated by the app).
    pub image: Option<String>,
    /// Embedded DDL for standalone pasted-SQL documents
    /// (`<name>.schemahouse.toml`).
    pub ddl: Option<String>,
    /// Sibling `.dbml` file name of a DBML document
    /// (`<name>.schemahouse.toml`). A bare file name, never a path.
    pub dbml: Option<String>,
}

/// `[schemas."<name>"]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchemaLayout {
    pub hidden: bool,
}

/// `[tables."<schema>"."<name>"]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableLayout {
    pub x: i32,
    pub y: i32,
    pub collapsed: bool,
    /// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`.
    pub color: Option<String>,
    pub hidden: bool,
    /// Id of the [`Area`] this table belongs to.
    pub area: Option<String>,
    /// Free-text annotation shown on the table.
    pub note: Option<String>,
    /// `[[tables."<schema>"."<name>".suppress]]`: lint findings on this
    /// table the team silenced (schema-lint plan R13, R14, KTD5). They live
    /// in the table's entry, so they move with an accepted rename and leave
    /// with a drop.
    pub suppress: BTreeMap<SuppressionKey, Suppression>,
}

impl TableLayout {
    pub fn at(x: i32, y: i32) -> Self {
        TableLayout {
            x,
            y,
            ..TableLayout::default()
        }
    }
}

/// `[lint]`: project lint settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LintSettings {
    /// Rule ids switched off for the project, written as
    /// `[lint.rules."<id>"] enabled = false`. Ids are open strings: an id
    /// this build has no rule for loads, round-trips and is ignored (KTD4).
    pub disabled_rules: BTreeSet<String>,
}

/// Which finding a suppression silences on its table: rule id plus the
/// object the finding is about (schema-lint plan R14, KTD6). Never a line
/// number or a generated constraint name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SuppressionKey {
    /// The rule id (`no-primary-key`, ...). An open string (KTD4).
    pub rule: String,
    pub object: SuppressionObject,
}

impl SuppressionKey {
    /// A finding about the table itself (`no-primary-key`).
    pub fn table(rule: impl Into<String>) -> Self {
        SuppressionKey {
            rule: rule.into(),
            object: SuppressionObject::Table,
        }
    }

    /// A finding about a foreign key, named by its columns in declaration
    /// order.
    pub fn columns<S: Into<String>>(
        rule: impl Into<String>,
        columns: impl IntoIterator<Item = S>,
    ) -> Self {
        SuppressionKey {
            rule: rule.into(),
            object: SuppressionObject::Columns(columns.into_iter().map(Into::into).collect()),
        }
    }

    /// A finding about a named index.
    pub fn index(rule: impl Into<String>, name: impl Into<String>) -> Self {
        SuppressionKey {
            rule: rule.into(),
            object: SuppressionObject::Index(name.into()),
        }
    }

    /// Names a rule and an object: no empty rule id, column list, column
    /// or index name.
    pub fn is_well_formed(&self) -> bool {
        !self.rule.is_empty()
            && match &self.object {
                SuppressionObject::Table => true,
                SuppressionObject::Columns(cols) => {
                    !cols.is_empty() && cols.iter().all(|c| !c.is_empty())
                }
                SuppressionObject::Index(name) => !name.is_empty(),
            }
    }
}

impl fmt::Display for SuppressionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.rule)?;
        match &self.object {
            SuppressionObject::Table => Ok(()),
            SuppressionObject::Columns(c) => write!(f, " on ({})", c.join(", ")),
            SuppressionObject::Index(i) => write!(f, " on index {i}"),
        }
    }
}

/// The object of a [`SuppressionKey`]. Written as no key, `columns = [..]`
/// or `index = ".."`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SuppressionObject {
    /// The table itself.
    Table,
    /// A foreign key's columns, in declaration order.
    Columns(Vec<String>),
    /// An index name.
    Index(String),
}

/// One suppression's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Suppression {
    /// Why the finding is intended; may be empty.
    pub reason: String,
}

/// `[areas."<id>"]`: a labelled, colored rectangle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub label: String,
    pub color: Option<String>,
}

/// `[notes."<id>"]`: a sticky note, optionally attached to tables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Note {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub color: Option<String>,
    /// Tables this note is attached to.
    pub tables: BTreeSet<QualifiedName>,
    /// Markdown text.
    pub text: String,
}

/// `[viewpoints."<id>"]`: a named subset of tables with its own positions
/// (focus-views plan KTD4). Colour, collapse and note stay on the shared
/// table entry ([`DiagramDoc::tables`]); a viewpoint holds only membership
/// and positions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Viewpoint {
    /// Display name, unique ignoring case when created or renamed in the
    /// app ([`crate::viewpoint::check_name`]). A merge can leave two equal
    /// names.
    pub name: String,
    /// `[viewpoints."<id>".tables."<schema>"."<name>"]`: one entry per
    /// member table.
    pub tables: BTreeMap<QualifiedName, ViewpointTable>,
}

/// A member table's position inside one [`Viewpoint`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewpointTable {
    pub x: i32,
    pub y: i32,
}

impl ViewpointTable {
    pub fn at(x: i32, y: i32) -> Self {
        ViewpointTable { x, y }
    }
}
