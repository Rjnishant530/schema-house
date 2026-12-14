//! Rule ids, severities and findings (KTD4, KTD6).

use std::fmt;

use sh_model::{QualifiedName, SuppressionKey, SuppressionObject};

/// A built-in rule. The document stores rule ids as open strings (KTD4);
/// this closed set is what the engine runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Rule {
    NoPrimaryKey,
    FkWithoutIndex,
    FkTypeMismatch,
    RedundantIndex,
    IsolatedTable,
}

impl Rule {
    /// Every rule, in report order (R1-R5).
    pub const ALL: [Rule; 5] = [
        Rule::NoPrimaryKey,
        Rule::FkWithoutIndex,
        Rule::FkTypeMismatch,
        Rule::RedundantIndex,
        Rule::IsolatedTable,
    ];

    /// The stable id written to `schemahouse.toml`. Never change these.
    pub const fn id(self) -> &'static str {
        match self {
            Rule::NoPrimaryKey => "no-primary-key",
            Rule::FkWithoutIndex => "fk-without-index",
            Rule::FkTypeMismatch => "fk-type-mismatch",
            Rule::RedundantIndex => "redundant-index",
            Rule::IsolatedTable => "isolated-table",
        }
    }

    /// The rule with this id, or `None` for an id this build does not know.
    pub fn from_id(id: &str) -> Option<Rule> {
        Rule::ALL.into_iter().find(|r| r.id() == id)
    }

    /// Fixed per rule (Key Decisions).
    pub const fn severity(self) -> Severity {
        match self {
            Rule::NoPrimaryKey | Rule::FkWithoutIndex | Rule::FkTypeMismatch => Severity::Warning,
            Rule::RedundantIndex | Rule::IsolatedTable => Severity::Info,
        }
    }

    /// A short human-readable title for group headings.
    pub const fn title(self) -> &'static str {
        match self {
            Rule::NoPrimaryKey => "Tables without a primary key",
            Rule::FkWithoutIndex => "Foreign keys without an index",
            Rule::FkTypeMismatch => "Foreign keys with mismatched types",
            Rule::RedundantIndex => "Redundant indexes",
            Rule::IsolatedTable => "Isolated tables",
        }
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// How much a finding matters. `Warning` orders above `Info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
}

impl Severity {
    pub const fn label(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
        }
    }
}

/// The foreign key or index a finding names, for marking its row (R10).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Subject {
    /// A foreign key of the finding's table.
    ForeignKey {
        columns: Vec<String>,
        referenced_table: QualifiedName,
    },
    /// An index of the finding's table.
    Index(String),
}

/// A copy-only fix the app can turn into SQL with `sh_export` (R19).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FixHint {
    /// Create an index on these columns of the finding's table.
    CreateIndex { columns: Vec<String> },
    /// Drop this index of the finding's table.
    DropIndex { name: String },
}

/// What makes two findings "the same" across schemas and for suppressions:
/// table plus rule id plus object (KTD6).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FindingId {
    pub table: QualifiedName,
    pub key: SuppressionKey,
}

/// One reported problem.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Finding {
    pub rule: Rule,
    pub table: QualifiedName,
    /// What the finding is about on its table (KTD6).
    pub object: SuppressionObject,
    /// One sentence, naming the table's objects but not the table itself.
    pub message: String,
    pub subject: Option<Subject>,
    pub fix: Option<FixHint>,
}

impl Finding {
    pub fn severity(&self) -> Severity {
        self.rule.severity()
    }

    /// The suppression key that silences this finding.
    pub fn key(&self) -> SuppressionKey {
        SuppressionKey {
            rule: self.rule.id().to_owned(),
            object: self.object.clone(),
        }
    }

    pub fn id(&self) -> FindingId {
        FindingId {
            table: self.table.clone(),
            key: self.key(),
        }
    }

    /// The stable order of every finding list: table, rule, object, then
    /// message (two findings may share an identity, KTD6).
    pub(crate) fn sort_key(&self) -> (&QualifiedName, &'static str, &SuppressionObject, &str) {
        (&self.table, self.rule.id(), &self.object, &self.message)
    }
}

/// Sorts findings into the stable order (see [`Finding`]).
pub(crate) fn sort(findings: &mut [Finding]) {
    findings.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
}
