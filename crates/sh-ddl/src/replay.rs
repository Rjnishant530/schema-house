//! Replays parsed statements, in order, against an in-memory [`SchemaModel`].
//!
//! Replay is tolerant: where a real database would reject a statement
//! (creating a table that exists, altering one that doesn't) the replay
//! records a warning and carries on with the most useful interpretation.
//!
//! What happens to each kind of statement:
//! - tables, views, materialized views, indexes, enum and composite types,
//!   schemas and comments are modelled (`CREATE`, `ALTER`, `DROP`, `RENAME`,
//!   `COMMENT ON`);
//! - schema objects the diagram can't draw (functions, procedures, triggers,
//!   sequences, domains, extensions, policies, rules, partitions, other
//!   types, virtual tables, exclusion constraints) go to
//!   [`SchemaModel::unrepresented`] and are removed again by their `DROP`;
//! - data, session, transaction, privilege and procedural statements
//!   (`INSERT`, `UPDATE`, `SELECT`, `SET`, `BEGIN`, `GRANT`, `USE`, ...) are
//!   ignored silently: they don't change the schema, and dumps are full of
//!   them;
//! - anything else is skipped with a "not represented" warning.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use sh_model::{
    CheckConstraint, Column, CompositeField, CompositeType, Dialect, EnumType, FkAction,
    ForeignKey, Identity, Index, PrimaryKey, QualifiedName, SchemaModel, Table, TableKind,
    UniqueConstraint, UnrepresentedObject,
};
use sqlparser::ast::{
    AlterColumnOperation, AlterIndexOperation, AlterSchemaOperation, AlterTable,
    AlterTableOperation, AlterType, AlterTypeAddValuePosition, AlterTypeOperation, AlterView,
    AlterViewOperation, ColumnOption, CommentDef, CommentObject, CreateIndex, CreateTable,
    CreateTableLikeKind, CreateTableOptions, CreateView, DataType, Expr, GeneratedAs, Ident,
    IdentityPropertyKind, IndexColumn, IndexType, MySQLColumnPosition, ObjectName, ObjectType,
    OrderBySort, Query, ReferentialAction, RenameTableNameKind, SchemaName, Select, SelectItem,
    SelectItemQualifiedWildcardKind, Set, SetExpr, SqlOption, Statement, TableConstraint,
    TableFactor, UserDefinedTypeRepresentation, Value,
};
use sqlparser::dialect::Dialect as SqlDialect;
use sqlparser::parser::{Parser, ParserOptions};

use crate::dialect_map::{fold, fold_unquoted, sqlparser_dialect};
use crate::rewrite::pg_dump_rewrite;
use crate::split::split;
use crate::{MAX_DDL_BYTES, MAX_NESTING_DEPTH, MAX_WARNING_CHARS, RECURSION_LIMIT, Warning};

/// Longest `detail` kept on an unrepresented object.
const MAX_DETAIL_CHARS: usize = 200;
/// Longest statement excerpt quoted in a warning.
const EXCERPT_CHARS: usize = 40;

/// A table-identity change the replay performed, in statement order (used
/// by provenance to carry table and column identities across renames and
/// to see drops followed by re-creation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TableEvent {
    /// A table or view that existed was renamed (incl. `SET SCHEMA` and
    /// schema renames). A table already at `new` is replaced.
    Renamed(QualifiedName, QualifiedName),
    /// A table or view that existed was dropped (incl. `DROP SCHEMA`).
    Dropped(QualifiedName),
    /// A column that existed on the table then named by the first field was
    /// renamed from the second field to the third.
    ColumnRenamed(QualifiedName, String, String),
}

pub(crate) struct Replay {
    dialect: Dialect,
    pub model: SchemaModel,
    pub warnings: Vec<Warning>,
    pub renames: Vec<(QualifiedName, QualifiedName)>,
    /// Effective renames and drops of modelled tables, and renames of their
    /// columns, in order.
    pub table_events: Vec<TableEvent>,
    /// Index into `warnings` of the warning for each statement skipped
    /// because it could not be parsed (or the script was too large to read),
    /// ascending.
    pub parse_failure_warnings: Vec<usize>,
    /// Schema unqualified names resolve to (changes with `SET search_path`).
    default_schema: String,
    /// The schema unqualified names resolve to at the start (and after
    /// `SET search_path TO DEFAULT`).
    base_schema: String,
    /// Temporary tables and views: never modelled, but known so statements
    /// touching them don't warn.
    temporary: BTreeSet<QualifiedName>,
    index: usize,
    line: usize,
}

impl Replay {
    /// Replays one whole script from an empty model, then normalizes the
    /// model and checks it against the SchemaHouse limits.
    pub fn run(sql: &str, dialect: Dialect) -> Replay {
        let mut r = Replay::new(dialect);
        if r.apply_script(sql) {
            r.finish();
        }
        r
    }

    /// An empty replay. Feed it scripts in order with [`Replay::apply_script`];
    /// the model, warnings and session state (such as `search_path`) carry
    /// from one script to the next.
    pub fn new(dialect: Dialect) -> Replay {
        Replay::with_default_schema(dialect, dialect.default_schema().unwrap_or(""))
    }

    /// An empty replay whose unqualified names resolve to `schema` instead
    /// of the dialect's default (Oracle: the user the migrations ran as).
    /// Ignored by schemaless dialects.
    pub fn with_default_schema(dialect: Dialect, schema: &str) -> Replay {
        Replay {
            dialect,
            model: SchemaModel::new(),
            warnings: Vec::new(),
            renames: Vec::new(),
            table_events: Vec::new(),
            parse_failure_warnings: Vec::new(),
            default_schema: schema.to_owned(),
            base_schema: schema.to_owned(),
            temporary: BTreeSet::new(),
            index: 0,
            line: 0,
        }
    }

    /// Applies one script's statements to the current model. Warning
    /// statement indexes and lines are relative to this script. Returns
    /// `false` (with one `line == 0` warning and nothing applied) when the
    /// script is over [`MAX_DDL_BYTES`].
    pub fn apply_script(&mut self, sql: &str) -> bool {
        self.index = 0;
        self.line = 0;
        if sql.len() > MAX_DDL_BYTES {
            self.record_parse_failure();
            self.warn_input(format!(
                "the script is {} bytes, over the {} byte import limit; nothing was imported",
                sql.len(),
                MAX_DDL_BYTES
            ));
            return false;
        }
        let sql = sh_model::strip_bom(sql);
        let parser_dialect = sqlparser_dialect(self.dialect);
        let dialect = self.dialect;
        for (index, raw) in split(sql, dialect).into_iter().enumerate() {
            self.index = index;
            self.line = raw.line;
            if raw.max_depth > MAX_NESTING_DEPTH {
                self.record_parse_failure();
                self.warn(format!(
                    "`{}` nests parentheses {} levels deep (limit {}); skipped",
                    excerpt(raw.text),
                    raw.max_depth,
                    MAX_NESTING_DEPTH
                ));
                continue;
            }
            match parse_text(&*parser_dialect, dialect, raw.text).or_else(|e| {
                // pg_dump clauses sqlparser can't parse: retry without them,
                // reporting the original error if that fails too.
                dialect
                    .is_postgres_family()
                    .then(|| pg_dump_rewrite(&*parser_dialect, raw.text))
                    .flatten()
                    .and_then(|text| parse_text(&*parser_dialect, dialect, &text).ok())
                    .ok_or(e)
            }) {
                Ok(statements) => {
                    for statement in &statements {
                        self.apply(statement);
                    }
                }
                Err(_) if ignorable_when_unparsed(raw.text, dialect) => {}
                Err(e) => {
                    self.record_parse_failure();
                    let e = relocate(&e, raw.line, raw.column);
                    self.warn(format!("could not parse `{}`: {e}", excerpt(raw.text)));
                }
            }
        }
        true
    }

    /// Marks the warning about to be pushed as a parse failure's.
    fn record_parse_failure(&mut self) {
        self.parse_failure_warnings.push(self.warnings.len());
    }

    /// Normalizes the model and warns when it breaks a SchemaHouse limit.
    pub fn finish(&mut self) {
        self.model.normalize();
        if let Err(e) = sh_model::limits::check_schema(&self.model) {
            self.warn_input(format!(
                "the imported schema exceeds a SchemaHouse limit: {e}"
            ));
        }
    }

    // ----- warnings and naming -------------------------------------------

    fn warn(&mut self, message: String) {
        self.warnings.push(Warning {
            statement_index: self.index,
            line: self.line,
            message: truncate(&message, MAX_WARNING_CHARS),
        });
    }

    fn warn_input(&mut self, message: String) {
        self.warnings.push(Warning {
            statement_index: 0,
            line: 0,
            message: truncate(&message, MAX_WARNING_CHARS),
        });
    }

    fn col(&self, ident: &Ident) -> String {
        fold(self.dialect, ident)
    }

    fn mysql(&self) -> bool {
        self.dialect.is_mysql_family()
    }

    fn pg(&self) -> bool {
        self.dialect.is_postgres_family()
    }

    /// Resolves an object name to a model key: the last part is the name,
    /// the one before it the schema (schemaless dialects always use `""`;
    /// unqualified names use the current default schema). Catalog / database
    /// prefixes are ignored.
    fn qualify(&self, name: &ObjectName) -> Option<QualifiedName> {
        let idents = name
            .0
            .iter()
            .map(|p| p.as_ident())
            .collect::<Option<Vec<&Ident>>>()?;
        let last = idents.last()?;
        let schema = if !self.dialect.uses_schemas() {
            String::new()
        } else if idents.len() >= 2 {
            self.col(idents[idents.len() - 2])
        } else {
            self.default_schema.clone()
        };
        Some(QualifiedName::new(schema, self.col(last)))
    }

    /// The folded last part of `name`: the object's own name, without schema.
    fn last_part(&self, name: &ObjectName) -> Option<String> {
        last_ident(name).map(|i| self.col(i))
    }

    fn qualify_or_warn(&mut self, name: &ObjectName) -> Option<QualifiedName> {
        let q = self.qualify(name);
        if q.is_none() {
            self.warn(format!(
                "unsupported object name `{}`; statement skipped",
                truncate(&name.to_string(), EXCERPT_CHARS)
            ));
        }
        q
    }

    /// The new name of a rename: a qualified target is used as is, an
    /// unqualified one stays in `old`'s schema.
    fn rename_target(&self, new: &ObjectName, old: &QualifiedName) -> Option<QualifiedName> {
        let q = self.qualify(new)?;
        if new.0.len() >= 2 && self.dialect.uses_schemas() {
            Some(q)
        } else {
            Some(QualifiedName::new(old.schema.clone(), q.name))
        }
    }

    // ----- statements ----------------------------------------------------

    fn apply(&mut self, statement: &Statement) {
        match statement {
            Statement::CreateTable(ct) => self.create_table(ct),
            Statement::AlterTable(at) => self.alter_table(at),
            Statement::CreateIndex(ci) => self.create_index(ci),
            Statement::CreateView(cv) => self.create_view(cv),
            Statement::AlterView(av) => self.alter_view(av),
            Statement::AlterIndex { name, operation } => self.alter_index(name, operation),
            Statement::Drop {
                object_type,
                if_exists,
                names,
                cascade,
                table,
                ..
            } => self.drop(*object_type, *if_exists, names, *cascade, table.as_ref()),
            Statement::CreateType {
                name,
                representation,
            } => self.create_type(name, representation.as_ref()),
            Statement::AlterType(at) => self.alter_type(at),
            Statement::Comment {
                object_type,
                object_name,
                comment,
                if_exists,
            } => self.comment(*object_type, object_name, comment.as_ref(), *if_exists),
            Statement::RenameTable(list) => {
                for rename in list {
                    let Some(old) = self.qualify_or_warn(&rename.old_name) else {
                        continue;
                    };
                    let Some(new) = self.rename_target(&rename.new_name, &old) else {
                        continue;
                    };
                    self.rename_table(old, new, false);
                }
            }
            Statement::CreateSchema { schema_name, .. } => {
                let name = match schema_name {
                    SchemaName::Simple(n) | SchemaName::NamedAuthorization(n, _) => {
                        self.last_part(n)
                    }
                    SchemaName::UnnamedAuthorization(user) => Some(self.col(user)),
                };
                if let Some(name) = name.filter(|_| self.dialect.uses_schemas()) {
                    self.model.schemas.insert(name);
                }
            }
            Statement::AlterSchema(a) => {
                for op in &a.operations {
                    if let AlterSchemaOperation::Rename { name } = op {
                        let old = self.last_part(&a.name);
                        let new = self.last_part(name);
                        if let (Some(old), Some(new)) = (old, new) {
                            self.rename_schema(&old, &new);
                        }
                    }
                }
            }
            Statement::CreateSequence { name, .. } => self.unrep_named("sequence", name, None),
            Statement::CreateFunction(f) => {
                let detail = f.args.as_ref().map(|args| {
                    let args: Vec<String> = args.iter().map(ToString::to_string).collect();
                    format!("({})", args.join(", "))
                });
                self.unrep_named("function", &f.name, detail);
            }
            Statement::CreateProcedure { name, .. } => self.unrep_named("procedure", name, None),
            Statement::CreateTrigger(t) => {
                let table = self.qualify(&t.table_name);
                if let Some(name) = self.qualify_or_warn(&t.name) {
                    let schema = table
                        .as_ref()
                        .map_or(name.schema.clone(), |t| t.schema.clone());
                    self.unrep(
                        "trigger",
                        QualifiedName::new(schema, name.name),
                        table,
                        None,
                    );
                }
            }
            Statement::CreateDomain(d) => {
                self.unrep_named("domain", &d.name, Some(d.data_type.to_string()));
            }
            Statement::CreateExtension(e) => {
                let schema = e.schema.as_ref().map(|s| self.col(s)).unwrap_or_default();
                self.unrep(
                    "extension",
                    QualifiedName::new(schema, self.col(&e.name)),
                    None,
                    None,
                );
            }
            Statement::CreatePolicy(p) => self.unrep_on_table("policy", &p.name, &p.table_name),
            Statement::CreateRule(rule) => {
                self.unrep_on_table("rule", &rule.name, &rule.table_name)
            }
            Statement::CreateVirtualTable {
                name, module_name, ..
            } => {
                let detail = Some(format!("USING {module_name}"));
                self.unrep_named("virtual_table", name, detail);
            }
            Statement::DropFunction(df) => {
                for desc in &df.func_desc {
                    self.drop_unrep("function", &desc.name, df.if_exists);
                }
            }
            Statement::DropProcedure {
                if_exists,
                proc_desc,
                ..
            } => {
                for desc in proc_desc {
                    self.drop_unrep("procedure", &desc.name, *if_exists);
                }
            }
            Statement::DropTrigger(dt) => {
                let table = dt.table_name.as_ref().and_then(|t| self.qualify(t));
                let name = last_ident(&dt.trigger_name);
                if let Some(name) = name.map(|n| self.col(n)) {
                    let before = self.model.unrepresented.len();
                    self.model.unrepresented.retain(|o| {
                        !(o.kind == "trigger"
                            && o.name == name
                            && (table.is_none() || o.table == table))
                    });
                    if before == self.model.unrepresented.len() && !dt.if_exists {
                        self.warn(format!("trigger {name} does not exist"));
                    }
                }
            }
            Statement::DropDomain(dd) => self.drop_unrep("domain", &dd.name, dd.if_exists),
            Statement::DropExtension(de) => {
                for name in &de.names {
                    let name = self.col(name);
                    self.model
                        .unrepresented
                        .retain(|o| !(o.kind == "extension" && o.name == name));
                }
            }
            Statement::DropPolicy(dp) => {
                let name = self.col(&dp.name);
                let table = self.qualify(&dp.table_name);
                self.model
                    .unrepresented
                    .retain(|o| !(o.kind == "policy" && o.name == name && o.table == table));
            }
            Statement::Execute {
                name: Some(name),
                parameters,
                ..
            } => self.execute(name, parameters),
            Statement::Set(set) => self.set(set),
            // Data, session, transaction, privilege, procedural and
            // client statements: no schema effect, ignored silently.
            Statement::Query(_)
            | Statement::Insert(_)
            | Statement::Update(_)
            | Statement::Delete(_)
            | Statement::Merge(_)
            | Statement::Copy { .. }
            | Statement::LoadData { .. }
            | Statement::Truncate(_)
            | Statement::Execute { .. }
            | Statement::Call(_)
            | Statement::StartTransaction { .. }
            | Statement::Commit { .. }
            | Statement::Rollback { .. }
            | Statement::Savepoint { .. }
            | Statement::ReleaseSavepoint { .. }
            | Statement::Grant(_)
            | Statement::GrantRole(_)
            | Statement::Revoke(_)
            | Statement::RevokeRole(_)
            | Statement::Deny(_)
            | Statement::AlterDefaultPrivileges(_)
            | Statement::CreateRole(_)
            | Statement::AlterRole { .. }
            | Statement::CreateUser(_)
            | Statement::AlterUser(_)
            | Statement::CreateDatabase { .. }
            | Statement::Use(_)
            | Statement::Pragma { .. }
            | Statement::Analyze(_)
            | Statement::Vacuum(_)
            | Statement::Lock(_)
            | Statement::LockTables { .. }
            | Statement::UnlockTables
            | Statement::Declare { .. }
            | Statement::Prepare { .. }
            | Statement::Deallocate { .. }
            | Statement::Discard { .. }
            | Statement::Reset(_)
            | Statement::Flush { .. }
            | Statement::Kill { .. }
            | Statement::Explain { .. }
            | Statement::ExplainTable { .. }
            | Statement::Fetch { .. }
            | Statement::Open(_)
            | Statement::Close { .. }
            | Statement::If(_)
            | Statement::While(_)
            | Statement::Case(_)
            | Statement::Raise(_)
            | Statement::Return(_)
            | Statement::Print(_)
            | Statement::RaisError { .. }
            | Statement::Throw(_)
            | Statement::WaitFor(_)
            | Statement::LISTEN { .. }
            | Statement::UNLISTEN { .. }
            | Statement::NOTIFY { .. }
            | Statement::RefreshMaterializedView(_) => {}
            Statement::ShowFunctions { .. }
            | Statement::ShowVariable { .. }
            | Statement::ShowStatus { .. }
            | Statement::ShowVariables { .. }
            | Statement::ShowCreate { .. }
            | Statement::ShowColumns { .. }
            | Statement::ShowCatalogs { .. }
            | Statement::ShowDatabases { .. }
            | Statement::ShowProcessList { .. }
            | Statement::ShowSchemas { .. }
            | Statement::ShowCharset(_)
            | Statement::ShowObjects(_)
            | Statement::ShowTables { .. }
            | Statement::ShowViews { .. }
            | Statement::ShowCollation { .. } => {}
            other => {
                let text = other.to_string();
                self.warn(format!(
                    "`{}` is not represented in the diagram; skipped",
                    excerpt(&text)
                ));
            }
        }
    }

    // ----- tables --------------------------------------------------------

    fn create_table(&mut self, ct: &CreateTable) {
        let Some(qn) = self.qualify_or_warn(&ct.name) else {
            return;
        };
        if ct.temporary {
            self.temporary.insert(qn);
            return;
        }
        if let Some(parent) = &ct.partition_of {
            let parent = self.qualify(parent);
            let detail = ct.for_values.as_ref().map(ToString::to_string);
            self.unrep("partition", qn, parent, detail);
            return;
        }
        if self.model.tables.contains_key(&qn) {
            if ct.if_not_exists {
                return;
            }
            if !ct.or_replace {
                self.warn(format!(
                    "table {qn} already exists; replaced by this definition"
                ));
            }
        }
        let mut t = Table::new(qn);
        for parent in ct.inherits.iter().flatten() {
            let parent = self
                .qualify(parent)
                .and_then(|p| self.model.table(&p).cloned());
            match parent {
                Some(parent) => {
                    for c in parent.columns {
                        if t.column(&c.name).is_none() {
                            t.columns.push(c);
                        }
                    }
                }
                None => self.warn(format!(
                    "a parent of {} is unknown; its inherited columns are missing",
                    t.name
                )),
            }
        }
        if let Some(like) = &ct.like {
            let (CreateTableLikeKind::Parenthesized(like) | CreateTableLikeKind::Plain(like)) =
                like;
            match self
                .qualify(&like.name)
                .and_then(|q| self.model.table(&q).cloned())
            {
                Some(source) => {
                    t.columns.extend(source.columns);
                    if self.mysql() {
                        t.primary_key = source.primary_key;
                        t.unique_constraints = source.unique_constraints;
                        t.check_constraints = source.check_constraints;
                        t.indexes = source.indexes;
                    }
                }
                None => self.warn(format!(
                    "LIKE source `{}` is unknown; its columns are missing",
                    truncate(&like.name.to_string(), EXCERPT_CHARS)
                )),
            }
        }
        for def in &ct.columns {
            let name = self.col(&def.name);
            let column = self.build_column(
                &mut t,
                name,
                &def.data_type,
                def.options.iter().map(|o| (o.name.as_ref(), &o.option)),
            );
            match t.columns.iter_mut().find(|c| c.name == column.name) {
                Some(existing) => *existing = column,
                None => t.columns.push(column),
            }
        }
        for constraint in &ct.constraints {
            self.apply_constraint(&mut t, constraint);
        }
        if let Some(query) = ct.query.as_ref().filter(|_| t.columns.is_empty()) {
            t.columns = self.query_columns(query);
        }
        if t.primary_key.is_none() {
            // ClickHouse: PRIMARY KEY expr, else the ORDER BY key.
            let key = ct
                .primary_key
                .as_deref()
                .and_then(|e| self.expr_columns(e))
                .or_else(|| {
                    let order_by = ct.order_by.as_ref()?;
                    if self.dialect != Dialect::ClickHouse {
                        return None;
                    }
                    let mut columns = Vec::new();
                    for e in order_by.iter() {
                        columns.extend(self.expr_columns(e)?);
                    }
                    Some(columns)
                });
            if let Some(columns) = key.filter(|c| !c.is_empty()) {
                t.primary_key = Some(PrimaryKey {
                    name: None,
                    columns,
                });
            }
        }
        t.comment = ct
            .comment
            .as_ref()
            .map(comment_text)
            .or_else(|| table_option_comment(&ct.table_options));
        finish_table(self.dialect, &mut t);
        self.model.insert_table(t);
    }

    /// Column names of an identifier or a tuple of identifiers.
    fn expr_columns(&self, e: &Expr) -> Option<Vec<String>> {
        match e {
            Expr::Identifier(id) => Some(vec![self.col(id)]),
            Expr::Nested(inner) => self.expr_columns(inner),
            Expr::Tuple(items) => {
                let mut out = Vec::new();
                for item in items {
                    out.extend(self.expr_columns(item)?);
                }
                Some(out)
            }
            _ => None,
        }
    }

    /// Builds a column from its type and options, applying column-level
    /// constraints (PRIMARY KEY, UNIQUE, REFERENCES, CHECK) to `t`.
    fn build_column<'o>(
        &mut self,
        t: &mut Table,
        name: String,
        data_type: &DataType,
        options: impl IntoIterator<Item = (Option<&'o Ident>, &'o ColumnOption)>,
    ) -> Column {
        let mut column = Column::new(name.clone(), data_type.to_string());
        let mut explicit_null = false;
        for (constraint_name, option) in options {
            let constraint_name = constraint_name.map(|i| self.col(i));
            match option {
                ColumnOption::Null => {
                    column.nullable = true;
                    explicit_null = true;
                }
                ColumnOption::NotNull => column.nullable = false,
                ColumnOption::Default(e) => column.default = Some(e.to_string()),
                ColumnOption::Materialized(e) | ColumnOption::Alias(e) => {
                    column.generated = Some(e.to_string());
                }
                ColumnOption::PrimaryKey(pk) => {
                    t.primary_key = Some(PrimaryKey {
                        name: constraint_name.or_else(|| pk.name.as_ref().map(|i| self.col(i))),
                        columns: vec![name.clone()],
                    });
                }
                ColumnOption::Unique(u) => t.unique_constraints.push(UniqueConstraint {
                    name: constraint_name.or_else(|| u.name.as_ref().map(|i| self.col(i))),
                    columns: vec![name.clone()],
                }),
                ColumnOption::ForeignKey(fk) => {
                    if let Some(mut f) = self.foreign_key(t, fk) {
                        if f.columns.is_empty() {
                            f.columns = vec![name.clone()];
                        }
                        f.name = constraint_name.or(f.name);
                        t.foreign_keys.push(f);
                    }
                }
                ColumnOption::Check(c) => t.check_constraints.push(CheckConstraint {
                    name: constraint_name.or_else(|| c.name.as_ref().map(|i| self.col(i))),
                    expression: c.expr.to_string(),
                }),
                ColumnOption::DialectSpecific(tokens) => {
                    let auto = tokens.iter().any(|t| {
                        let t = t.to_string();
                        t.eq_ignore_ascii_case("AUTO_INCREMENT")
                            || t.eq_ignore_ascii_case("AUTOINCREMENT")
                    });
                    if auto {
                        column.identity = Some(Identity::AutoIncrement);
                    }
                }
                ColumnOption::Comment(c) => column.comment = Some(c.clone()),
                ColumnOption::Generated {
                    generated_as,
                    generation_expr,
                    ..
                } => match generation_expr {
                    Some(e) => column.generated = Some(e.to_string()),
                    None => {
                        column.identity = Some(match generated_as {
                            GeneratedAs::ByDefault => Identity::ByDefault,
                            GeneratedAs::Always | GeneratedAs::ExpStored => Identity::Always,
                        });
                        column.nullable = false;
                    }
                },
                ColumnOption::Identity(kind) => {
                    column.identity = Some(match kind {
                        IdentityPropertyKind::Autoincrement(_) => Identity::AutoIncrement,
                        IdentityPropertyKind::Identity(_) => Identity::ByDefault,
                    });
                    column.nullable = false;
                }
                _ => {}
            }
        }
        if self.dialect == Dialect::ClickHouse {
            column.nullable = explicit_null || column.data_type.starts_with("Nullable(");
        }
        column
    }

    fn foreign_key(
        &mut self,
        t: &Table,
        fk: &sqlparser::ast::ForeignKeyConstraint,
    ) -> Option<ForeignKey> {
        let referenced_table = self.qualify_or_warn(&fk.foreign_table)?;
        let mut referenced_columns: Vec<String> =
            fk.referred_columns.iter().map(|c| self.col(c)).collect();
        if referenced_columns.is_empty() {
            let target = if referenced_table == t.name {
                Some(t)
            } else {
                self.model.table(&referenced_table)
            };
            if let Some(pk) = target.and_then(|x| x.primary_key.as_ref()) {
                referenced_columns = pk.columns.clone();
            }
        }
        Some(ForeignKey {
            name: fk.name.as_ref().map(|i| self.col(i)),
            columns: fk.columns.iter().map(|c| self.col(c)).collect(),
            referenced_table,
            referenced_columns,
            on_delete: fk_action(fk.on_delete),
            on_update: fk_action(fk.on_update),
        })
    }

    fn key_column(&self, ic: &IndexColumn) -> String {
        match &ic.column.expr {
            Expr::Identifier(id) => self.col(id),
            e => e.to_string(),
        }
    }

    fn index_column(&self, ic: &IndexColumn) -> String {
        let mut s = self.key_column(ic);
        if let Some(class) = &ic.operator_class {
            s.push(' ');
            s.push_str(&class.to_string());
        }
        if let Some(OrderBySort::Desc) = ic.column.options.sort {
            s.push_str(" DESC");
        }
        match ic.column.options.nulls_first {
            Some(true) => s.push_str(" NULLS FIRST"),
            Some(false) => s.push_str(" NULLS LAST"),
            None => {}
        }
        s
    }

    fn apply_constraint(&mut self, t: &mut Table, constraint: &TableConstraint) {
        match constraint {
            TableConstraint::PrimaryKey(pk) => {
                t.primary_key = Some(PrimaryKey {
                    name: pk.name.as_ref().map(|i| self.col(i)),
                    columns: pk.columns.iter().map(|c| self.key_column(c)).collect(),
                });
            }
            TableConstraint::Unique(u) => {
                let name = u.name.as_ref().or(u.index_name.as_ref());
                t.unique_constraints.push(UniqueConstraint {
                    name: name.map(|i| self.col(i)),
                    columns: u.columns.iter().map(|c| self.key_column(c)).collect(),
                });
            }
            TableConstraint::ForeignKey(fk) => {
                if let Some(f) = self.foreign_key(t, fk) {
                    t.foreign_keys.push(f);
                }
            }
            TableConstraint::Check(c) => t.check_constraints.push(CheckConstraint {
                name: c.name.as_ref().map(|i| self.col(i)),
                expression: c.expr.to_string(),
            }),
            TableConstraint::Index(ix) => {
                let columns: Vec<String> =
                    ix.columns.iter().map(|c| self.index_column(c)).collect();
                let name = match &ix.name {
                    Some(n) => self.col(n),
                    None => self.default_index_name(t, &columns),
                };
                t.indexes.push(Index {
                    name,
                    columns,
                    unique: false,
                    method: ix.index_type.as_ref().map(index_method),
                    predicate: None,
                });
            }
            TableConstraint::FulltextOrSpatial(fs) => {
                let columns: Vec<String> =
                    fs.columns.iter().map(|c| self.index_column(c)).collect();
                let name = match &fs.opt_index_name {
                    Some(n) => self.col(n),
                    None => self.default_index_name(t, &columns),
                };
                let method = if fs.fulltext { "fulltext" } else { "spatial" };
                t.indexes.push(Index {
                    name,
                    columns,
                    unique: false,
                    method: Some(method.to_owned()),
                    predicate: None,
                });
            }
            TableConstraint::PrimaryKeyUsingIndex(c) | TableConstraint::UniqueUsingIndex(c) => {
                let index_name = self.col(&c.index_name);
                let Some(pos) = t.indexes.iter().position(|i| i.name == index_name) else {
                    self.warn(format!(
                        "index {index_name} does not exist on {}; constraint skipped",
                        t.name
                    ));
                    return;
                };
                let index = t.indexes.remove(pos);
                let name = Some(c.name.as_ref().map_or(index_name, |n| self.col(n)));
                if matches!(constraint, TableConstraint::PrimaryKeyUsingIndex(_)) {
                    t.primary_key = Some(PrimaryKey {
                        name,
                        columns: index.columns,
                    });
                } else {
                    t.unique_constraints.push(UniqueConstraint {
                        name,
                        columns: index.columns,
                    });
                }
            }
            TableConstraint::Exclude(ex) => {
                let name = ex.name.as_ref().map(|n| self.col(n)).unwrap_or_default();
                let qn = QualifiedName::new(t.name.schema.clone(), name);
                self.unrep(
                    "exclusion_constraint",
                    qn,
                    Some(t.name.clone()),
                    Some(constraint.to_string()),
                );
            }
        }
    }

    /// A name for an unnamed index: MySQL names it after its first column,
    /// PostgreSQL-style `<table>_<columns>_idx` elsewhere; numbered if taken.
    fn default_index_name(&self, t: &Table, columns: &[String]) -> String {
        let simple = |c: &String| {
            let first = c.split(' ').next().unwrap_or_default();
            if first.is_empty() || first.contains('(') {
                "expr".to_owned()
            } else {
                first.to_owned()
            }
        };
        let base = if self.mysql() {
            columns.first().map_or_else(|| "index".to_owned(), simple)
        } else {
            let cols: Vec<String> = columns.iter().map(simple).collect();
            format!("{}_{}_idx", t.name.name, cols.join("_"))
        };
        let taken = |n: &str| t.indexes.iter().any(|i| i.name == n);
        if !taken(&base) {
            return base;
        }
        (2..)
            .map(|k| format!("{base}_{k}"))
            .find(|n| !taken(n))
            .unwrap_or(base)
    }

    fn alter_table(&mut self, at: &AlterTable) {
        let Some(mut current) = self.qualify_or_warn(&at.name) else {
            return;
        };
        if self.temporary.contains(&current) {
            return;
        }
        for op in &at.operations {
            if let AlterTableOperation::RenameTable { table_name } = op {
                let (RenameTableNameKind::As(new) | RenameTableNameKind::To(new)) = table_name;
                let Some(new) = self.rename_target(new, &current) else {
                    self.warn("unsupported rename target; skipped".to_owned());
                    return;
                };
                self.rename_table(current.clone(), new.clone(), at.if_exists);
                current = new;
                continue;
            }
            let Some(mut t) = self.model.tables.remove(&current) else {
                if !at.if_exists {
                    self.warn(format!(
                        "table {current} does not exist; ALTER TABLE skipped"
                    ));
                }
                return;
            };
            self.alter_op(&mut t, op);
            finish_table(self.dialect, &mut t);
            self.model.tables.insert(current.clone(), t);
        }
    }

    fn alter_op(&mut self, t: &mut Table, op: &AlterTableOperation) {
        match op {
            AlterTableOperation::AddConstraint { constraint, .. } => {
                self.apply_constraint(t, constraint);
            }
            AlterTableOperation::AddColumn {
                if_not_exists,
                column_def,
                column_position,
                ..
            } => {
                let name = self.col(&column_def.name);
                if t.column(&name).is_some() {
                    if !*if_not_exists {
                        self.warn(format!(
                            "column {name} already exists on {}; skipped",
                            t.name
                        ));
                    }
                    return;
                }
                let column = self.build_column(
                    t,
                    name,
                    &column_def.data_type,
                    column_def
                        .options
                        .iter()
                        .map(|o| (o.name.as_ref(), &o.option)),
                );
                let at = self.position(t, column_position.as_ref());
                t.columns.insert(at, column);
            }
            AlterTableOperation::DropColumn {
                column_names,
                if_exists,
                drop_behavior,
                ..
            } => {
                for name in column_names {
                    let name = self.col(name);
                    if t.column(&name).is_none() {
                        if !*if_exists {
                            self.warn(format!("column {name} does not exist on {}", t.name));
                        }
                        continue;
                    }
                    drop_column(t, &name);
                    if matches!(drop_behavior, Some(sqlparser::ast::DropBehavior::Cascade)) {
                        for other in self.model.tables.values_mut() {
                            other.foreign_keys.retain(|f| {
                                !(f.referenced_table == t.name
                                    && f.referenced_columns.contains(&name))
                            });
                        }
                    }
                }
            }
            AlterTableOperation::RenameColumn {
                old_column_name,
                new_column_name,
            } => {
                let (old, new) = (self.col(old_column_name), self.col(new_column_name));
                if t.column(&old).is_none() {
                    self.warn(format!("column {old} does not exist on {}", t.name));
                    return;
                }
                self.rename_column(t, &old, &new);
            }
            AlterTableOperation::DropConstraint {
                if_exists, name, ..
            } => {
                let name = self.col(name);
                if !self.drop_constraint(t, &name) && !*if_exists {
                    self.warn(format!("constraint {name} does not exist on {}", t.name));
                }
            }
            AlterTableOperation::DropPrimaryKey { .. } => t.primary_key = None,
            AlterTableOperation::DropForeignKey { name, .. } => {
                let name = self.col(name);
                let before = t.foreign_keys.len();
                t.foreign_keys
                    .retain(|f| f.name.as_deref() != Some(name.as_str()));
                if before == t.foreign_keys.len() {
                    self.warn(format!("foreign key {name} does not exist on {}", t.name));
                }
            }
            AlterTableOperation::DropIndex { name } => {
                let name = self.col(name);
                let before = t.indexes.len() + t.unique_constraints.len();
                t.indexes.retain(|i| i.name != name);
                t.unique_constraints
                    .retain(|u| u.name.as_deref() != Some(name.as_str()));
                if before == t.indexes.len() + t.unique_constraints.len() {
                    self.warn(format!("index {name} does not exist on {}", t.name));
                }
            }
            AlterTableOperation::RenameConstraint { old_name, new_name } => {
                let (old, new) = (self.col(old_name), self.col(new_name));
                if !rename_constraint(t, &old, &new) {
                    self.warn(format!("constraint {old} does not exist on {}", t.name));
                }
            }
            AlterTableOperation::AlterColumn { column_name, op } => {
                let name = self.col(column_name);
                let dialect = self.dialect;
                let Some(column) = t.columns.iter_mut().find(|c| c.name == name) else {
                    self.warn(format!("column {name} does not exist on {}", t.name));
                    return;
                };
                match op {
                    AlterColumnOperation::SetNotNull => column.nullable = false,
                    AlterColumnOperation::DropNotNull => column.nullable = true,
                    AlterColumnOperation::SetDefault { value } => {
                        column.default = Some(value.to_string());
                    }
                    AlterColumnOperation::DropDefault => column.default = None,
                    AlterColumnOperation::SetDataType { data_type, .. } => {
                        column.data_type = data_type.to_string();
                        if dialect == Dialect::ClickHouse {
                            column.nullable = column.data_type.starts_with("Nullable(");
                        }
                    }
                    AlterColumnOperation::AddGenerated { generated_as, .. } => {
                        column.identity = Some(match generated_as {
                            Some(GeneratedAs::ByDefault) => Identity::ByDefault,
                            _ => Identity::Always,
                        });
                        column.nullable = false;
                    }
                    _ => {}
                }
            }
            AlterTableOperation::ChangeColumn {
                old_name,
                new_name,
                data_type,
                options,
                column_position,
            } => {
                let (old, new) = (self.col(old_name), self.col(new_name));
                if t.column(&old).is_none() {
                    self.warn(format!("column {old} does not exist on {}", t.name));
                    return;
                }
                if old != new {
                    self.rename_column(t, &old, &new);
                }
                self.redefine_column(t, new, data_type, options, column_position.as_ref());
            }
            AlterTableOperation::ModifyColumn {
                col_name,
                data_type,
                options,
                column_position,
            } => {
                let name = self.col(col_name);
                if t.column(&name).is_none() {
                    self.warn(format!("column {name} does not exist on {}", t.name));
                    return;
                }
                self.redefine_column(t, name, data_type, options, column_position.as_ref());
            }
            // No effect on the diagram.
            AlterTableOperation::OwnerTo { .. }
            | AlterTableOperation::EnableRowLevelSecurity
            | AlterTableOperation::DisableRowLevelSecurity
            | AlterTableOperation::ForceRowLevelSecurity
            | AlterTableOperation::NoForceRowLevelSecurity
            | AlterTableOperation::EnableTrigger { .. }
            | AlterTableOperation::DisableTrigger { .. }
            | AlterTableOperation::EnableAlwaysTrigger { .. }
            | AlterTableOperation::EnableReplicaTrigger { .. }
            | AlterTableOperation::EnableRule { .. }
            | AlterTableOperation::DisableRule { .. }
            | AlterTableOperation::EnableAlwaysRule { .. }
            | AlterTableOperation::EnableReplicaRule { .. }
            | AlterTableOperation::ReplicaIdentity { .. }
            | AlterTableOperation::SetTblProperties { .. }
            | AlterTableOperation::SetLogged
            | AlterTableOperation::SetUnlogged
            | AlterTableOperation::Algorithm { .. }
            | AlterTableOperation::Lock { .. }
            | AlterTableOperation::AutoIncrement { .. }
            | AlterTableOperation::ValidateConstraint { .. }
            | AlterTableOperation::SetOptionsParens { .. }
            | AlterTableOperation::ResetOptions { .. } => {}
            other => {
                let text = other.to_string();
                self.warn(format!(
                    "ALTER TABLE {} `{}` is not represented; ignored",
                    t.name,
                    excerpt(&text)
                ));
            }
        }
    }

    /// MySQL `CHANGE` / `MODIFY`: the column is fully redefined.
    fn redefine_column(
        &mut self,
        t: &mut Table,
        name: String,
        data_type: &DataType,
        options: &[ColumnOption],
        position: Option<&MySQLColumnPosition>,
    ) {
        let column = self.build_column(
            t,
            name.clone(),
            data_type,
            options.iter().map(|o| (None, o)),
        );
        let Some(pos) = t.columns.iter().position(|c| c.name == name) else {
            return;
        };
        t.columns.remove(pos);
        let at = match position {
            Some(p) => self.position(t, Some(p)),
            None => pos,
        };
        t.columns.insert(at.min(t.columns.len()), column);
    }

    fn position(&mut self, t: &Table, position: Option<&MySQLColumnPosition>) -> usize {
        match position {
            None => t.columns.len(),
            Some(MySQLColumnPosition::First) => 0,
            Some(MySQLColumnPosition::After(after)) => {
                let after = self.col(after);
                match t.columns.iter().position(|c| c.name == after) {
                    Some(p) => p + 1,
                    None => {
                        self.warn(format!("column {after} does not exist on {}", t.name));
                        t.columns.len()
                    }
                }
            }
        }
    }

    /// Renames a column of `t` (which is outside the model) and every
    /// reference to it, including foreign keys of other tables.
    fn rename_column(&mut self, t: &mut Table, old: &str, new: &str) {
        if old != new && t.column(old).is_some() {
            self.table_events.push(TableEvent::ColumnRenamed(
                t.name.clone(),
                old.to_owned(),
                new.to_owned(),
            ));
        }
        let rename = |c: &mut String| {
            if c == old {
                *c = new.to_owned();
            }
        };
        for c in &mut t.columns {
            rename(&mut c.name);
        }
        if let Some(pk) = &mut t.primary_key {
            pk.columns.iter_mut().for_each(rename);
        }
        for u in &mut t.unique_constraints {
            u.columns.iter_mut().for_each(rename);
        }
        let own = t.name.clone();
        for f in &mut t.foreign_keys {
            f.columns.iter_mut().for_each(rename);
            if f.referenced_table == own {
                f.referenced_columns.iter_mut().for_each(rename);
            }
        }
        for i in &mut t.indexes {
            for c in &mut i.columns {
                if c == old {
                    *c = new.to_owned();
                } else if let Some(rest) = c.strip_prefix(old).filter(|r| r.starts_with(' ')) {
                    *c = format!("{new}{rest}");
                }
            }
        }
        for other in self.model.tables.values_mut() {
            for f in &mut other.foreign_keys {
                if f.referenced_table == own {
                    f.referenced_columns.iter_mut().for_each(rename);
                }
            }
        }
    }

    /// Drops the constraint `name` from `t`. PostgreSQL default names
    /// (`t_pkey`, `t_col_fkey`, `t_col_key`) match unnamed constraints.
    fn drop_constraint(&self, t: &mut Table, name: &str) -> bool {
        let pg = self.pg();
        let table = t.name.name.clone();
        let default = |columns: &[String], suffix: &str| {
            pg && name == format!("{table}_{}_{suffix}", columns.join("_"))
        };
        let matches = |n: &Option<String>, columns: &[String], suffix: &str| match n {
            Some(n) => n == name,
            None => default(columns, suffix),
        };
        let mut found = false;
        if let Some(pk) = &t.primary_key {
            let pk_default = pg && pk.name.is_none() && name == format!("{table}_pkey");
            if pk.name.as_deref() == Some(name) || pk_default {
                t.primary_key = None;
                found = true;
            }
        }
        let before = t.foreign_keys.len() + t.unique_constraints.len() + t.check_constraints.len();
        t.foreign_keys
            .retain(|f| !matches(&f.name, &f.columns, "fkey"));
        t.unique_constraints
            .retain(|u| !matches(&u.name, &u.columns, "key"));
        t.check_constraints
            .retain(|c| c.name.as_deref() != Some(name));
        let after = t.foreign_keys.len() + t.unique_constraints.len() + t.check_constraints.len();
        found || before != after
    }

    /// Renames a table or view, updating foreign keys and attached
    /// unrepresented objects, and records the rename.
    fn rename_table(&mut self, old: QualifiedName, new: QualifiedName, if_exists: bool) {
        self.renames.push((old.clone(), new.clone()));
        if self.temporary.remove(&old) {
            self.temporary.insert(new);
            return;
        }
        let Some(mut t) = self.model.tables.remove(&old) else {
            if !if_exists {
                self.warn(format!("table {old} does not exist; rename skipped"));
            }
            return;
        };
        self.table_events
            .push(TableEvent::Renamed(old.clone(), new.clone()));
        if self.model.tables.contains_key(&new) {
            self.warn(format!(
                "{new} already exists; replaced by the renamed {old}"
            ));
        }
        t.name = new.clone();
        for f in &mut t.foreign_keys {
            if f.referenced_table == old {
                f.referenced_table = new.clone();
            }
        }
        for other in self.model.tables.values_mut() {
            for f in &mut other.foreign_keys {
                if f.referenced_table == old {
                    f.referenced_table = new.clone();
                }
            }
        }
        for o in &mut self.model.unrepresented {
            if o.table.as_ref() == Some(&old) {
                o.table = Some(new.clone());
            }
        }
        self.model.insert_table(t);
    }

    fn rename_schema(&mut self, old: &str, new: &str) {
        if !self.dialect.uses_schemas() {
            return;
        }
        let moved: Vec<QualifiedName> = self
            .model
            .tables
            .keys()
            .filter(|k| k.schema == old)
            .cloned()
            .collect();
        for qn in moved {
            let target = QualifiedName::new(new, qn.name.clone());
            self.rename_table(qn, target, false);
        }
        let rekey = |q: &mut QualifiedName| {
            if q.schema == old {
                q.schema = new.to_owned();
            }
        };
        for t in self.model.tables.values_mut() {
            t.foreign_keys
                .iter_mut()
                .for_each(|f| rekey(&mut f.referenced_table));
        }
        let enums = std::mem::take(&mut self.model.enums);
        for (_, mut e) in enums {
            rekey(&mut e.name);
            self.model.insert_enum(e);
        }
        let composites = std::mem::take(&mut self.model.composites);
        for (_, mut c) in composites {
            rekey(&mut c.name);
            self.model.insert_composite(c);
        }
        for o in &mut self.model.unrepresented {
            if o.schema == old {
                o.schema = new.to_owned();
            }
        }
        self.model.schemas.remove(old);
        self.model.schemas.insert(new.to_owned());
    }

    // ----- indexes -------------------------------------------------------

    fn create_index(&mut self, ci: &CreateIndex) {
        let Some(table) = self.qualify_or_warn(&ci.table_name) else {
            return;
        };
        if self.temporary.contains(&table) {
            return;
        }
        let Some(mut t) = self.model.tables.remove(&table) else {
            self.warn(format!(
                "table {table} does not exist; CREATE INDEX skipped"
            ));
            return;
        };
        let columns: Vec<String> = ci.columns.iter().map(|c| self.index_column(c)).collect();
        let name = match ci.name.as_ref().and_then(last_ident) {
            Some(n) => self.col(n),
            None => self.default_index_name(&t, &columns),
        };
        let index = Index {
            name: name.clone(),
            columns,
            unique: ci.unique,
            method: ci.using.as_ref().map(index_method),
            predicate: ci.predicate.as_ref().map(ToString::to_string),
        };
        match t.indexes.iter_mut().find(|i| i.name == name) {
            Some(existing) => {
                if !ci.if_not_exists {
                    self.warn(format!(
                        "index {name} already exists on {table}; replaced by this definition"
                    ));
                    *existing = index;
                }
            }
            None => t.indexes.push(index),
        }
        self.model.tables.insert(table, t);
    }

    /// Finds the table holding index `name` (searching the named schema,
    /// else the default schema first, then everywhere).
    fn find_index(&self, name: &ObjectName) -> Option<(QualifiedName, String)> {
        let idents: Vec<&Ident> = name.0.iter().filter_map(|p| p.as_ident()).collect();
        let index = self.col(idents.last()?);
        let schema = (idents.len() >= 2 && self.dialect.uses_schemas())
            .then(|| self.col(idents[idents.len() - 2]));
        let holds = |t: &&Table| t.indexes.iter().any(|i| i.name == index);
        let found = match schema {
            Some(s) => self
                .model
                .tables
                .values()
                .filter(|t| t.name.schema == s)
                .find(holds),
            None => self
                .model
                .tables
                .values()
                .filter(|t| t.name.schema == self.default_schema)
                .find(holds)
                .or_else(|| self.model.tables.values().find(holds)),
        };
        found.map(|t| (t.name.clone(), index))
    }

    fn alter_index(&mut self, name: &ObjectName, operation: &AlterIndexOperation) {
        let AlterIndexOperation::RenameIndex { index_name } = operation;
        let new = self.last_part(index_name);
        let (Some((table, old)), Some(new)) = (self.find_index(name), new) else {
            self.warn(format!(
                "index `{}` does not exist; rename skipped",
                truncate(&name.to_string(), EXCERPT_CHARS)
            ));
            return;
        };
        if let Some(t) = self.model.table_mut(&table) {
            for i in &mut t.indexes {
                if i.name == old {
                    i.name = new.clone();
                }
            }
        }
    }

    // ----- views ---------------------------------------------------------

    fn create_view(&mut self, cv: &CreateView) {
        let Some(qn) = self.qualify_or_warn(&cv.name) else {
            return;
        };
        if cv.temporary {
            self.temporary.insert(qn);
            return;
        }
        if self.model.tables.contains_key(&qn) {
            if cv.if_not_exists {
                return;
            }
            if !cv.or_replace && !cv.or_alter {
                self.warn(format!("{qn} already exists; replaced by this view"));
            }
        }
        let mut t = Table::new(qn);
        t.kind = if cv.materialized {
            TableKind::MaterializedView
        } else {
            TableKind::View
        };
        let names: Vec<String> = cv.columns.iter().map(|c| self.col(&c.name)).collect();
        t.columns = self.view_columns(&cv.query, &names);
        for (column, def) in t.columns.iter_mut().zip(&cv.columns) {
            if let Some(dt) = &def.data_type {
                column.data_type = dt.to_string();
            }
        }
        t.view_definition = Some(cv.query.to_string());
        t.comment = cv.comment.clone();
        self.model.insert_table(t);
    }

    /// Columns derived from `query`, renamed positionally to `names` when
    /// the view lists its column names.
    fn view_columns(&self, query: &Query, names: &[String]) -> Vec<Column> {
        let mut columns = self.query_columns(query);
        if names.is_empty() {
            return columns;
        }
        columns.resize_with(names.len(), || Column::new("", ""));
        for (c, n) in columns.iter_mut().zip(names) {
            c.name = n.clone();
        }
        columns
    }

    fn alter_view(&mut self, av: &AlterView) {
        let Some(qn) = self.qualify_or_warn(&av.name) else {
            return;
        };
        match &av.operation {
            AlterViewOperation::RenameTo { new_name } => {
                if let Some(new) = self.rename_target(new_name, &qn) {
                    self.rename_table(qn, new, av.if_exists);
                }
            }
            AlterViewOperation::SetSchema { schema_name } => {
                let schema = self.last_part(schema_name);
                if let Some(schema) = schema.filter(|_| self.dialect.uses_schemas()) {
                    let new = QualifiedName::new(schema, qn.name.clone());
                    self.rename_table(qn, new, av.if_exists);
                }
            }
            AlterViewOperation::As { columns, query, .. } => {
                let names: Vec<String> = columns.iter().map(|c| self.col(c)).collect();
                let derived = self.view_columns(query, &names);
                match self.model.table_mut(&qn) {
                    Some(t) => {
                        t.columns = derived;
                        t.view_definition = Some(query.to_string());
                    }
                    None if !av.if_exists => {
                        self.warn(format!("view {qn} does not exist; ALTER VIEW skipped"));
                    }
                    None => {}
                }
            }
            AlterViewOperation::RenameColumn {
                old_column_name,
                new_column_name,
            } => {
                let (old, new) = (self.col(old_column_name), self.col(new_column_name));
                if let Some(mut t) = self.model.tables.remove(&qn) {
                    self.rename_column(&mut t, &old, &new);
                    self.model.tables.insert(qn, t);
                }
            }
            _ => {}
        }
    }

    /// Output columns of a query: names from identifiers and aliases, types
    /// looked up in the tables it reads (or taken from a `CAST`), `""` when
    /// unknown. View columns are always nullable.
    fn query_columns(&self, query: &Query) -> Vec<Column> {
        self.set_expr_columns(&query.body)
    }

    fn set_expr_columns(&self, body: &SetExpr) -> Vec<Column> {
        match body {
            SetExpr::Select(select) => self.select_columns(select),
            SetExpr::Query(q) => self.query_columns(q),
            SetExpr::SetOperation { left, .. } => self.set_expr_columns(left),
            _ => Vec::new(),
        }
    }

    fn select_columns(&self, select: &Select) -> Vec<Column> {
        let mut relations: Vec<(String, Vec<Column>)> = Vec::new();
        for from in &select.from {
            self.relation(&from.relation, &mut relations);
            for join in &from.joins {
                self.relation(&join.relation, &mut relations);
            }
        }
        let mut out = Vec::new();
        for item in &select.projection {
            match item {
                SelectItem::UnnamedExpr(e) => out.push(self.derived_column(e, None, &relations)),
                SelectItem::ExprWithAlias { expr, alias } => {
                    out.push(self.derived_column(expr, Some(alias), &relations));
                }
                SelectItem::ExprWithAliases { expr, aliases } => {
                    out.push(self.derived_column(expr, aliases.first(), &relations));
                }
                SelectItem::Wildcard(_) => {
                    for (_, columns) in &relations {
                        out.extend(columns.iter().map(plain_column));
                    }
                }
                SelectItem::QualifiedWildcard(
                    SelectItemQualifiedWildcardKind::ObjectName(n),
                    _,
                ) => {
                    let label = self.last_part(n);
                    if let Some((_, columns)) =
                        relations.iter().find(|(l, _)| Some(l) == label.as_ref())
                    {
                        out.extend(columns.iter().map(plain_column));
                    }
                }
                SelectItem::QualifiedWildcard(..) => {}
            }
        }
        out
    }

    fn relation(&self, factor: &TableFactor, out: &mut Vec<(String, Vec<Column>)>) {
        match factor {
            TableFactor::Table { name, alias, .. } => {
                let Some(qn) = self.qualify(name) else {
                    return;
                };
                let columns = self
                    .model
                    .table(&qn)
                    .map(|t| t.columns.clone())
                    .unwrap_or_default();
                let label = alias.as_ref().map_or(qn.name, |a| self.col(&a.name));
                out.push((label, columns));
            }
            TableFactor::Derived {
                subquery, alias, ..
            } => {
                let label = alias
                    .as_ref()
                    .map(|a| self.col(&a.name))
                    .unwrap_or_default();
                out.push((label, self.query_columns(subquery)));
            }
            _ => {}
        }
    }

    fn derived_column(
        &self,
        e: &Expr,
        alias: Option<&Ident>,
        relations: &[(String, Vec<Column>)],
    ) -> Column {
        let lookup = |qualifier: Option<&str>, name: &str| {
            relations
                .iter()
                .filter(|(label, _)| qualifier.is_none_or(|q| q == label))
                .find_map(|(_, cols)| cols.iter().find(|c| c.name == name))
                .map(|c| c.data_type.clone())
                .unwrap_or_default()
        };
        let (name, data_type) = match e {
            Expr::Identifier(id) => {
                let name = self.col(id);
                let ty = lookup(None, &name);
                (name, ty)
            }
            Expr::CompoundIdentifier(parts) => {
                let name = parts.last().map(|i| self.col(i)).unwrap_or_default();
                let qualifier = (parts.len() >= 2).then(|| self.col(&parts[parts.len() - 2]));
                let ty = lookup(qualifier.as_deref(), &name);
                (name, ty)
            }
            Expr::Cast {
                expr, data_type, ..
            } => {
                let inner = self.derived_column(expr, None, relations);
                (inner.name, data_type.to_string())
            }
            Expr::Nested(inner) => {
                let inner = self.derived_column(inner, None, relations);
                (inner.name, inner.data_type)
            }
            other => (other.to_string(), String::new()),
        };
        let name = alias.map_or(name, |a| self.col(a));
        Column::new(name, data_type)
    }

    // ----- drop ----------------------------------------------------------

    fn drop(
        &mut self,
        object_type: ObjectType,
        if_exists: bool,
        names: &[ObjectName],
        cascade: bool,
        table: Option<&ObjectName>,
    ) {
        match object_type {
            ObjectType::Table
            | ObjectType::View
            | ObjectType::MaterializedView
            | ObjectType::ForeignTable => {
                for name in names {
                    let Some(qn) = self.qualify_or_warn(name) else {
                        continue;
                    };
                    if self.temporary.remove(&qn) {
                        continue;
                    }
                    if self.model.tables.remove(&qn).is_none() {
                        if !if_exists {
                            self.warn(format!("{qn} does not exist; DROP skipped"));
                        }
                        continue;
                    }
                    self.table_events.push(TableEvent::Dropped(qn.clone()));
                    self.model
                        .unrepresented
                        .retain(|o| o.table.as_ref() != Some(&qn));
                    if cascade {
                        for t in self.model.tables.values_mut() {
                            t.foreign_keys.retain(|f| f.referenced_table != qn);
                        }
                    }
                }
            }
            ObjectType::Index => {
                for name in names {
                    let target = match table.and_then(|t| self.qualify(t)) {
                        Some(t) => self.last_part(name).map(|index| (t, index)),
                        None => self.find_index(name),
                    };
                    let removed = target.is_some_and(|(t, index)| {
                        self.model.table_mut(&t).is_some_and(|t| {
                            let before = t.indexes.len();
                            t.indexes.retain(|i| i.name != index);
                            before != t.indexes.len()
                        })
                    });
                    if !removed && !if_exists {
                        self.warn(format!(
                            "index `{}` does not exist; DROP skipped",
                            truncate(&name.to_string(), EXCERPT_CHARS)
                        ));
                    }
                }
            }
            ObjectType::Type => {
                for name in names {
                    let Some(qn) = self.qualify_or_warn(name) else {
                        continue;
                    };
                    let removed = self.model.enums.remove(&qn).is_some()
                        || self.model.composites.remove(&qn).is_some()
                        || self.remove_unrep("type", &qn);
                    if !removed && !if_exists {
                        self.warn(format!("type {qn} does not exist; DROP skipped"));
                    }
                }
            }
            ObjectType::Sequence => {
                for name in names {
                    self.drop_unrep("sequence", name, if_exists);
                }
            }
            ObjectType::Schema if self.dialect.uses_schemas() => {
                for name in names {
                    let Some(schema) = self.last_part(name) else {
                        continue;
                    };
                    self.model.schemas.remove(&schema);
                    let events = &mut self.table_events;
                    self.model.tables.retain(|k, _| {
                        let keep = k.schema != schema;
                        if !keep {
                            events.push(TableEvent::Dropped(k.clone()));
                        }
                        keep
                    });
                    self.model.enums.retain(|k, _| k.schema != schema);
                    self.model.composites.retain(|k, _| k.schema != schema);
                    self.model.unrepresented.retain(|o| o.schema != schema);
                }
            }
            _ => {}
        }
    }

    // ----- types ---------------------------------------------------------

    fn create_type(
        &mut self,
        name: &ObjectName,
        representation: Option<&UserDefinedTypeRepresentation>,
    ) {
        let Some(qn) = self.qualify_or_warn(name) else {
            return;
        };
        match representation {
            Some(UserDefinedTypeRepresentation::Enum { labels }) => {
                self.model.insert_enum(EnumType {
                    name: qn,
                    values: labels.iter().map(|l| l.value.clone()).collect(),
                });
            }
            Some(UserDefinedTypeRepresentation::Composite { attributes }) => {
                let fields = attributes
                    .iter()
                    .map(|a| CompositeField {
                        name: self.col(&a.name),
                        data_type: a.data_type.to_string(),
                    })
                    .collect();
                self.model
                    .insert_composite(CompositeType { name: qn, fields });
            }
            other => {
                let detail = other.map(ToString::to_string);
                self.unrep("type", qn, None, detail);
            }
        }
    }

    fn alter_type(&mut self, at: &AlterType) {
        let Some(qn) = self.qualify_or_warn(&at.name) else {
            return;
        };
        match &at.operation {
            AlterTypeOperation::Rename(r) => {
                let new = QualifiedName::new(qn.schema.clone(), self.col(&r.new_name));
                if let Some(mut e) = self.model.enums.remove(&qn) {
                    e.name = new;
                    self.model.insert_enum(e);
                } else if let Some(mut c) = self.model.composites.remove(&qn) {
                    c.name = new;
                    self.model.insert_composite(c);
                } else {
                    self.warn(format!("type {qn} does not exist; rename skipped"));
                }
            }
            AlterTypeOperation::AddValue(add) => {
                let value = add.value.value.clone();
                let Some(e) = self.model.enums.get_mut(&qn) else {
                    self.warn(format!("enum {qn} does not exist; ADD VALUE skipped"));
                    return;
                };
                if e.values.contains(&value) {
                    if !add.if_not_exists {
                        self.warn(format!("enum {qn} already has the value; skipped"));
                    }
                    return;
                }
                let at = match &add.position {
                    Some(AlterTypeAddValuePosition::Before(v)) => {
                        e.values.iter().position(|x| *x == v.value)
                    }
                    Some(AlterTypeAddValuePosition::After(v)) => {
                        e.values.iter().position(|x| *x == v.value).map(|p| p + 1)
                    }
                    None => None,
                };
                let at = at.unwrap_or(e.values.len());
                e.values.insert(at, value);
            }
            AlterTypeOperation::RenameValue(rv) => {
                let Some(e) = self.model.enums.get_mut(&qn) else {
                    self.warn(format!("enum {qn} does not exist; RENAME VALUE skipped"));
                    return;
                };
                for v in &mut e.values {
                    if *v == rv.from.value {
                        *v = rv.to.value.clone();
                    }
                }
            }
        }
    }

    // ----- comments, session, SQL Server ---------------------------------

    fn comment(
        &mut self,
        object_type: CommentObject,
        name: &ObjectName,
        comment: Option<&String>,
        if_exists: bool,
    ) {
        match object_type {
            CommentObject::Table
            | CommentObject::View
            | CommentObject::MaterializedView
            | CommentObject::ForeignTable => {
                let Some(qn) = self.qualify_or_warn(name) else {
                    return;
                };
                match self.model.table_mut(&qn) {
                    Some(t) => t.comment = comment.cloned(),
                    None if !if_exists && !self.temporary.contains(&qn) => {
                        self.warn(format!("{qn} does not exist; COMMENT skipped"));
                    }
                    None => {}
                }
            }
            CommentObject::Column => {
                let Some((column, table)) = name.0.split_last() else {
                    return;
                };
                let (Some(column), Some(qn)) = (
                    column.as_ident().map(|i| self.col(i)),
                    self.qualify(&ObjectName(table.to_vec())),
                ) else {
                    return;
                };
                let found = self
                    .model
                    .table_mut(&qn)
                    .and_then(|t| t.columns.iter_mut().find(|c| c.name == column))
                    .map(|c| c.comment = comment.cloned())
                    .is_some();
                if !found && !if_exists && !self.temporary.contains(&qn) {
                    self.warn(format!(
                        "column {qn}.{column} does not exist; COMMENT skipped"
                    ));
                }
            }
            _ => {}
        }
    }

    /// `SET search_path` (PostgreSQL, CockroachDB) changes the default schema.
    fn set(&mut self, set: &Set) {
        let Set::SingleAssignment {
            variable, values, ..
        } = set
        else {
            return;
        };
        let is_search_path =
            last_ident(variable).is_some_and(|i| i.value.eq_ignore_ascii_case("search_path"));
        if !self.pg() || !is_search_path {
            return;
        }
        let mut entries = Vec::new();
        for v in values {
            match v {
                Expr::Identifier(id) => entries.push(self.col(id)),
                Expr::Value(v) => {
                    if let Value::SingleQuotedString(s) = &v.value {
                        for part in s.split(',') {
                            let part = part.trim();
                            if let Some(q) =
                                part.strip_prefix('"').and_then(|p| p.strip_suffix('"'))
                            {
                                entries.push(q.to_owned());
                            } else {
                                entries.push(fold_unquoted(self.dialect, part));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(first) = entries
            .into_iter()
            .find(|e| !e.is_empty() && e != "$user" && e != "pg_catalog")
        {
            self.default_schema = if first.eq_ignore_ascii_case("default") {
                self.base_schema.clone()
            } else {
                first
            };
        }
    }

    /// SQL Server `EXEC sp_rename 'schema.old', 'new' [, 'OBJECT' | 'COLUMN'
    /// | 'INDEX']`.
    fn execute(&mut self, name: &ObjectName, parameters: &[Expr]) {
        let is_sp_rename =
            last_ident(name).is_some_and(|i| i.value.eq_ignore_ascii_case("sp_rename"));
        if !is_sp_rename {
            return;
        }
        let strings: Vec<&str> = parameters
            .iter()
            .filter_map(|p| match p {
                Expr::Value(v) => match &v.value {
                    Value::SingleQuotedString(s) | Value::NationalStringLiteral(s) => {
                        Some(s.as_str())
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();
        if strings.len() < 2 || strings.len() != parameters.len() {
            self.warn("sp_rename with unsupported arguments; skipped".to_owned());
            return;
        }
        let parts = split_mssql_name(strings[0], self.dialect);
        let new = split_mssql_name(strings[1], self.dialect)
            .pop()
            .unwrap_or_default();
        let kind = strings.get(2).map(|k| k.to_ascii_uppercase());
        let table_of = |parts: &[String], default: &str| match parts {
            [.., schema, table] => QualifiedName::new(schema.clone(), table.clone()),
            [table] => QualifiedName::new(default, table.clone()),
            [] => QualifiedName::new(default, ""),
        };
        match kind.as_deref() {
            None | Some("OBJECT") => {
                let old = table_of(&parts, &self.default_schema);
                if self.model.tables.contains_key(&old) || !self.rename_any_constraint(&old, &new) {
                    let new = QualifiedName::new(old.schema.clone(), new);
                    self.rename_table(old, new, false);
                }
            }
            Some("COLUMN") => {
                let Some((column, rest)) = parts.split_last() else {
                    return;
                };
                let qn = table_of(rest, &self.default_schema);
                match self.model.tables.remove(&qn) {
                    Some(mut t) => {
                        self.rename_column(&mut t, column, &new);
                        self.model.tables.insert(qn, t);
                    }
                    None => self.warn(format!("table {qn} does not exist; sp_rename skipped")),
                }
            }
            Some("INDEX") => {
                let Some((index, rest)) = parts.split_last() else {
                    return;
                };
                let qn = table_of(rest, &self.default_schema);
                let renamed = self.model.table_mut(&qn).is_some_and(|t| {
                    t.indexes
                        .iter_mut()
                        .filter(|i| i.name == *index)
                        .map(|i| i.name = new.clone())
                        .count()
                        > 0
                });
                if !renamed {
                    self.warn(format!(
                        "index {index} does not exist on {qn}; sp_rename skipped"
                    ));
                }
            }
            Some(_) => {}
        }
    }

    /// Renames a constraint named `old.name` in any table of `old.schema`.
    fn rename_any_constraint(&mut self, old: &QualifiedName, new: &str) -> bool {
        let mut found = false;
        for t in self.model.tables.values_mut() {
            if t.name.schema == old.schema {
                found |= rename_constraint(t, &old.name, new);
            }
        }
        found
    }

    // ----- unrepresented objects -----------------------------------------

    fn unrep(
        &mut self,
        kind: &str,
        name: QualifiedName,
        table: Option<QualifiedName>,
        detail: Option<String>,
    ) {
        self.model.unrepresented.push(UnrepresentedObject {
            kind: kind.to_owned(),
            schema: name.schema,
            name: name.name,
            table,
            detail: detail.map(|d| truncate(&d, MAX_DETAIL_CHARS)),
        });
    }

    fn unrep_named(&mut self, kind: &str, name: &ObjectName, detail: Option<String>) {
        if let Some(qn) = self.qualify_or_warn(name) {
            self.unrep(kind, qn, None, detail);
        }
    }

    /// An object that belongs to a table (a policy or rule): named in the
    /// table's schema and attached to it.
    fn unrep_on_table(&mut self, kind: &str, name: &Ident, table_name: &ObjectName) {
        let table = self.qualify(table_name);
        let schema = table.as_ref().map(|t| t.schema.clone()).unwrap_or_default();
        self.unrep(
            kind,
            QualifiedName::new(schema, self.col(name)),
            table,
            None,
        );
    }

    fn remove_unrep(&mut self, kind: &str, qn: &QualifiedName) -> bool {
        let before = self.model.unrepresented.len();
        self.model
            .unrepresented
            .retain(|o| !(o.kind == kind && o.schema == qn.schema && o.name == qn.name));
        before != self.model.unrepresented.len()
    }

    fn drop_unrep(&mut self, kind: &str, name: &ObjectName, if_exists: bool) {
        let Some(qn) = self.qualify_or_warn(name) else {
            return;
        };
        if !self.remove_unrep(kind, &qn) && !if_exists {
            self.warn(format!("{kind} {qn} does not exist; DROP skipped"));
        }
    }
}

// ----- free helpers ------------------------------------------------------

/// The last part of `name`: the object's own name, without schema or database.
fn last_ident(name: &ObjectName) -> Option<&Ident> {
    name.0.last().and_then(|p| p.as_ident())
}

/// Parses one statement's text. Parser panics are caught and reported as
/// errors (defence in depth: input is untrusted).
fn parse_text(
    parser_dialect: &dyn SqlDialect,
    dialect: Dialect,
    text: &str,
) -> Result<Vec<Statement>, String> {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut options =
            ParserOptions::new().with_trailing_commas(parser_dialect.supports_trailing_commas());
        // T-SQL batches separate statements by newlines as often as by `;`.
        options.require_semicolon_stmt_delimiter = dialect != Dialect::SqlServer;
        Parser::new(parser_dialect)
            .with_options(options)
            .with_recursion_limit(RECURSION_LIMIT)
            .try_with_sql(text)?
            .parse_statements()
    }));
    match result {
        Ok(Ok(statements)) => Ok(statements),
        Ok(Err(e)) => {
            let message = e.to_string();
            Err(message
                .strip_prefix("sql parser error: ")
                .unwrap_or(&message)
                .to_owned())
        }
        Err(_) => Err("the SQL parser failed on this statement".to_owned()),
    }
}

/// Rewrites a parser message's `at Line: L, Column: C` (relative to the
/// statement text) to the position in the whole script.
fn relocate(message: &str, line: usize, column: usize) -> String {
    const MARK: &str = " at Line: ";
    let Some(at) = message.rfind(MARK) else {
        return message.to_owned();
    };
    let rest = &message[at + MARK.len()..];
    let Some((l, c)) = rest.split_once(", Column: ") else {
        return message.to_owned();
    };
    let (Ok(l), Ok(c)) = (l.trim().parse::<usize>(), c.trim().parse::<usize>()) else {
        return message.to_owned();
    };
    let abs_line = line + l.saturating_sub(1);
    let abs_col = if l <= 1 {
        column + c.saturating_sub(1)
    } else {
        c
    };
    format!("{}{MARK}{abs_line}, Column: {abs_col}", &message[..at])
}

/// Primary-key columns are NOT NULL (except in SQLite, which reports them as
/// declared); self-referencing foreign keys without a column list point at
/// the primary key.
fn finish_table(dialect: Dialect, t: &mut Table) {
    if let Some(pk) = &t.primary_key {
        if dialect != Dialect::Sqlite {
            for c in &mut t.columns {
                if pk.columns.contains(&c.name) {
                    c.nullable = false;
                }
            }
        }
        let own = t.name.clone();
        for f in &mut t.foreign_keys {
            if f.referenced_table == own && f.referenced_columns.is_empty() {
                f.referenced_columns = pk.columns.clone();
            }
        }
    }
}

/// Removes a column and every key, constraint and index that uses it.
fn drop_column(t: &mut Table, name: &str) {
    let name = name.to_owned();
    t.columns.retain(|c| c.name != name);
    if t.primary_key
        .as_ref()
        .is_some_and(|pk| pk.columns.contains(&name))
    {
        t.primary_key = None;
    }
    t.unique_constraints.retain(|u| !u.columns.contains(&name));
    t.foreign_keys.retain(|f| !f.columns.contains(&name));
    let prefix = format!("{name} ");
    t.indexes.retain(|i| {
        !i.columns
            .iter()
            .any(|c| *c == name || c.starts_with(&prefix))
    });
}

fn rename_constraint(t: &mut Table, old: &str, new: &str) -> bool {
    let mut found = false;
    let mut rename = |n: &mut Option<String>| {
        if n.as_deref() == Some(old) {
            *n = Some(new.to_owned());
            found = true;
        }
    };
    if let Some(pk) = &mut t.primary_key {
        rename(&mut pk.name);
    }
    t.foreign_keys.iter_mut().for_each(|f| rename(&mut f.name));
    t.unique_constraints
        .iter_mut()
        .for_each(|u| rename(&mut u.name));
    t.check_constraints
        .iter_mut()
        .for_each(|c| rename(&mut c.name));
    found
}

fn fk_action(action: Option<ReferentialAction>) -> FkAction {
    match action {
        None | Some(ReferentialAction::NoAction) => FkAction::NoAction,
        Some(ReferentialAction::Restrict) => FkAction::Restrict,
        Some(ReferentialAction::Cascade) => FkAction::Cascade,
        Some(ReferentialAction::SetNull) => FkAction::SetNull,
        Some(ReferentialAction::SetDefault) => FkAction::SetDefault,
    }
}

fn index_method(t: &IndexType) -> String {
    t.to_string().to_ascii_lowercase()
}

fn comment_text(c: &CommentDef) -> String {
    match c {
        CommentDef::WithEq(s) | CommentDef::WithoutEq(s) => s.clone(),
    }
}

fn table_option_comment(options: &CreateTableOptions) -> Option<String> {
    let options = match options {
        CreateTableOptions::None => return None,
        CreateTableOptions::With(o)
        | CreateTableOptions::Options(o)
        | CreateTableOptions::Plain(o)
        | CreateTableOptions::TableProperties(o) => o,
    };
    options.iter().find_map(|o| match o {
        SqlOption::Comment(c) => Some(comment_text(c)),
        _ => None,
    })
}

fn plain_column(c: &Column) -> Column {
    Column::new(c.name.clone(), c.data_type.clone())
}

/// Splits a SQL Server object name string (`[dbo].[t]`, `dbo.t`) into its
/// parts; bracketed or double-quoted parts are kept exactly.
fn split_mssql_name(s: &str, dialect: Dialect) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = s.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '[' | '"' if current.is_empty() => {
                let close = if c == '[' { ']' } else { '"' };
                quoted = true;
                while let Some(d) = chars.next() {
                    if d == close {
                        if chars.peek() == Some(&close) {
                            chars.next();
                            current.push(close);
                        } else {
                            break;
                        }
                    } else {
                        current.push(d);
                    }
                }
            }
            '.' => {
                let part = std::mem::take(&mut current);
                parts.push(if quoted {
                    part
                } else {
                    fold_unquoted(dialect, part.trim())
                });
                quoted = false;
            }
            c => current.push(c),
        }
    }
    parts.push(if quoted {
        current
    } else {
        fold_unquoted(dialect, current.trim())
    });
    parts
}

/// Leading keywords of statements with no schema effect. They are ignored
/// when parsed, so they are also ignored (no warning) when `sqlparser`
/// can't parse them: dumps are full of vendor session and data syntax.
const NO_SCHEMA_EFFECT: &[&str] = &[
    "INSERT",
    "UPDATE",
    "DELETE",
    "REPLACE",
    "MERGE",
    "UPSERT",
    "COPY",
    "SELECT",
    "VALUES",
    "SET",
    "RESET",
    "BEGIN",
    "START",
    "COMMIT",
    "ROLLBACK",
    "END",
    "SAVEPOINT",
    "RELEASE",
    "GRANT",
    "REVOKE",
    "DENY",
    "USE",
    "PRAGMA",
    "ANALYZE",
    "VACUUM",
    "TRUNCATE",
    "LOCK",
    "UNLOCK",
    "LOAD",
    "SHOW",
    "EXPLAIN",
    "CALL",
    "DO",
    "CHECKPOINT",
    "CLUSTER",
    "REINDEX",
    "REFRESH",
    "NOTIFY",
    "LISTEN",
    "UNLISTEN",
    "PRINT",
    "SECURITY",
];

/// Whether a statement that failed to parse has no schema effect: a
/// [`NO_SCHEMA_EFFECT`] statement, `ALTER ... OWNER TO ...`, PostgreSQL
/// `ALTER SEQUENCE` (sequences are not drawn) or mysqldump's
/// `ALTER TABLE ... DISABLE KEYS` / `ENABLE KEYS`.
fn ignorable_when_unparsed(text: &str, dialect: Dialect) -> bool {
    let mut text = text.trim();
    // mysqldump wraps statements in `/*!NNNNN ... */` conditional comments.
    if let Some(rest) = text.strip_prefix("/*!") {
        text = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        text = text.strip_suffix("*/").unwrap_or(text).trim();
    }
    let words: Vec<&str> = text.split_ascii_whitespace().take(3).collect();
    let Some(first) = words.first() else {
        return true;
    };
    let first = first.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
    if NO_SCHEMA_EFFECT
        .iter()
        .any(|k| k.eq_ignore_ascii_case(first))
    {
        return true;
    }
    if !first.eq_ignore_ascii_case("ALTER") {
        return false;
    }
    let second_is = |w: &str| words.get(1).is_some_and(|s| s.eq_ignore_ascii_case(w));
    let tail: Vec<&str> = text.split_ascii_whitespace().rev().take(3).collect();
    let tail_is = |a: &str, b: &str| {
        tail.len() >= 2 && tail[1].eq_ignore_ascii_case(a) && tail[0].eq_ignore_ascii_case(b)
    };
    let owner_to = tail.len() == 3
        && tail[2].eq_ignore_ascii_case("OWNER")
        && tail[1].eq_ignore_ascii_case("TO");
    let pg = dialect.is_postgres_family();
    let mysql = dialect.is_mysql_family();
    owner_to
        || (pg && second_is("SEQUENCE"))
        || (mysql
            && second_is("TABLE")
            && (tail_is("DISABLE", "KEYS") || tail_is("ENABLE", "KEYS")))
}

/// The first few characters of a statement, on one line.
fn excerpt(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate(&flat, EXCERPT_CHARS)
}

fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((at, _)) => format!("{}...", &s[..at]),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relocates_parser_positions() {
        assert_eq!(
            relocate("Expected: x, found: y at Line: 1, Column: 5", 10, 3),
            "Expected: x, found: y at Line: 10, Column: 7"
        );
        assert_eq!(
            relocate("Expected: x at Line: 3, Column: 2", 10, 3),
            "Expected: x at Line: 12, Column: 2"
        );
        assert_eq!(relocate("no position", 10, 3), "no position");
    }

    #[test]
    fn splits_sql_server_names() {
        assert_eq!(
            split_mssql_name("[dbo].[Old Name]", Dialect::SqlServer),
            vec!["dbo", "Old Name"]
        );
        assert_eq!(
            split_mssql_name("dbo.t", Dialect::SqlServer),
            vec!["dbo", "t"]
        );
    }

    #[test]
    fn truncates_on_char_boundaries() {
        assert_eq!(truncate("héllo", 2), "hé...");
        assert_eq!(truncate("hi", 2), "hi");
    }
}
