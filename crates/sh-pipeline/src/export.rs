//! Export dispatch and the committed view (KTD7, R13, R15, R16, R24).
//!
//! [`export_bytes`] turns a schema, a document and options into the bytes
//! of one format. The app's Export dialog calls it with its in-memory
//! workspace; `schemahouse-cli export` calls it with a [`CommittedView`]
//! built from the committed files. So the two produce the same bytes
//! whenever the app's state equals the committed files.
//!
//! Dialect rules: SQL is the document's dialect (`doc.source.dialect`);
//! DBML is the project's (status) dialect, PostgreSQL when it has none.
//! PNG rasterizes an SVG drawn without a background and fills the
//! background through [`PngOptions`].
//!
//! HTML is the viewer (`sh_export::export_html`) of the whole diagram: the
//! input's title, dialect and [`BuildInfo`], and the options' version. It
//! ignores the theme, scale, background and selection.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

pub use sh_export::BuildInfo;
use sh_export::{ExportError, PngOptions, PngScale, SvgOptions, Theme, ViewerMeta};
use sh_model::{DiagramDoc, Dialect, QualifiedName, SchemaModel};
use sh_project::{Project, ProjectStatus};

use crate::maintain::status_message;
use crate::placement::layout_metrics;
use crate::status::{CommittedStatus, StatusClass, classify, last_included};

/// The dialect DBML uses when nothing names one: DBML export of a project
/// without a dialect, and in the app, parsing a DBML document without a
/// `Project { database_type }` or stored dialect.
pub const DBML_FALLBACK_DIALECT: Dialect = Dialect::PostgreSql;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ExportFormat {
    #[default]
    Svg,
    Png,
    Sql,
    Dbml,
    Html,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Svg => "svg",
            ExportFormat::Png => "png",
            ExportFormat::Sql => "sql",
            ExportFormat::Dbml => "dbml",
            ExportFormat::Html => "html",
        }
    }
}

/// What one export draws or writes.
#[derive(Debug, Clone)]
pub struct ExportInput<'a> {
    pub schema: &'a SchemaModel,
    pub doc: &'a DiagramDoc,
    /// The project name (DBML's project title, the viewer's title).
    pub title: &'a str,
    /// The project's dialect, for DBML and the viewer's header; `None`
    /// falls back to [`DBML_FALLBACK_DIALECT`] for DBML.
    pub dialect: Option<Dialect>,
    /// The viewer header's build information ([`build_info`] of an opened
    /// project); `None` for a DBML document or pasted SQL, whose header
    /// shows only the title and dialect.
    pub build: Option<BuildInfo>,
}

/// The Export dialog's options. `theme` and `selection` apply to SVG and
/// PNG, `scale` and `transparent` to PNG only, `version` to HTML only.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExportOptions {
    pub theme: Theme,
    pub scale: PngScale,
    /// PNG without the theme's background.
    pub transparent: bool,
    /// `Some`: only these tables (see [`SvgOptions::selection`]).
    pub selection: Option<BTreeSet<QualifiedName>>,
    /// The SchemaHouse version the viewer's footer names (R25): the app's
    /// or the CLI's package version, which are released together.
    pub version: String,
}

impl ExportOptions {
    /// The SVG options: the theme and selection, no background.
    pub fn svg_options(&self) -> SvgOptions {
        SvgOptions {
            theme: self.theme,
            selection: self.selection.clone(),
            ..SvgOptions::default()
        }
    }

    /// The PNG options: the scale, and the theme's background unless
    /// transparent.
    pub fn png_options(&self) -> PngOptions {
        PngOptions {
            scale: self.scale,
            background: (!self.transparent).then(|| self.theme.background()),
        }
    }
}

/// Why an export produced no bytes.
#[derive(Debug)]
pub enum ExportFailure {
    /// SQL needs the document's dialect.
    NoDialect,
    /// Rasterizing failed (e.g. [`ExportError::TooLarge`]).
    Png(ExportError),
}

impl fmt::Display for ExportFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportFailure::NoDialect => write!(f, "the project has no dialect yet"),
            ExportFailure::Png(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ExportFailure {}

/// The bytes of `input` in `format`. Deterministic: the same inputs give
/// the same bytes.
pub fn export_bytes(
    input: &ExportInput,
    format: ExportFormat,
    options: &ExportOptions,
) -> Result<Vec<u8>, ExportFailure> {
    let svg = || {
        sh_export::export_svg_with_metrics(
            input.schema,
            input.doc,
            &options.svg_options(),
            layout_metrics(),
        )
    };
    match format {
        ExportFormat::Svg => Ok(svg().into_bytes()),
        ExportFormat::Png => {
            sh_export::export_png(&svg(), &options.png_options()).map_err(ExportFailure::Png)
        }
        ExportFormat::Sql => {
            let dialect = input.doc.source.dialect.ok_or(ExportFailure::NoDialect)?;
            Ok(sh_export::export_sql(input.schema, dialect).into_bytes())
        }
        ExportFormat::Dbml => {
            let dialect = input.dialect.unwrap_or(DBML_FALLBACK_DIALECT);
            Ok(
                sh_dbml::emit(input.schema, dialect, Some(input.doc), Some(input.title))
                    .into_bytes(),
            )
        }
        ExportFormat::Html => {
            let meta = ViewerMeta {
                title: input.title.to_string(),
                dialect: input.dialect,
                version: options.version.clone(),
                build: input.build.clone(),
            };
            Ok(sh_export::export_html_with_metrics(
                input.schema,
                input.doc,
                &meta,
                layout_metrics(),
            )
            .into_bytes())
        }
    }
}

/// The committed diagram as an export sees it: the snapshot's schema, the
/// saved layout with missing tables placed in memory (R16), and the
/// viewer's metadata (R24).
#[derive(Debug, Clone, PartialEq)]
pub struct CommittedView {
    pub schema: SchemaModel,
    pub doc: DiagramDoc,
    pub meta: ViewMeta,
}

impl CommittedView {
    /// The export inputs: the project name as the title and the project's
    /// dialect, as the app passes them.
    pub fn input(&self) -> ExportInput<'_> {
        ExportInput {
            schema: &self.schema,
            doc: &self.doc,
            title: &self.meta.title,
            dialect: self.meta.dialect,
            build: Some(self.meta.build.clone()),
        }
    }
}

/// What the viewer's header shows about the committed diagram (R24).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewMeta {
    /// The project folder's name, as the app titles it.
    pub title: String,
    /// The project's dialect.
    pub dialect: Option<Dialect>,
    /// The snapshot's provenance and staleness.
    pub build: BuildInfo,
}

/// The viewer header's build information for an opened project, mapped
/// from its status exactly as [`CommittedStatus::view`] maps it. The app
/// passes its workspace's project and status, so app and CLI headers match
/// for the same committed files (R15, R24). Unlike the view it never
/// refuses: a status without a snapshot has no last unit and is not
/// executed.
pub fn build_info(project: &Project, status: &ProjectStatus) -> BuildInfo {
    build_info_of(&classify(project, status), status)
}

fn build_info_of(class: &StatusClass, status: &ProjectStatus) -> BuildInfo {
    let (stale_count, history_rewritten) = match class {
        StatusClass::NewMigrations(n) => (n.added.len(), false),
        StatusClass::HistoryRewritten(h) => (h.added.len(), true),
        _ => (0, false),
    };
    BuildInfo {
        last_unit: last_included(status).map(str::to_owned),
        executed: status
            .snapshot
            .as_ref()
            .is_some_and(|s| s.provenance.executed),
        stale: class.is_stale(),
        stale_count,
        history_rewritten,
    }
}

/// Why there is no committed view: a SchemaHouse file is conflicted or
/// unreadable, there is no toml or no snapshot, or the migrations can't be
/// read (so staleness is unknown). Nothing was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewRefused(pub StatusClass);

impl fmt::Display for ViewRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            StatusClass::NoSnapshot => write!(
                f,
                "there is no schemahouse.snapshot.json yet; build the diagram first"
            ),
            class => write!(f, "{}", status_message(class)),
        }
    }
}

impl std::error::Error for ViewRefused {}

impl CommittedStatus {
    /// The committed view (KTD7). Refuses conflicted or unreadable files, a
    /// missing toml or snapshot, and migrations that can't be read.
    pub fn view(&self) -> Result<CommittedView, ViewRefused> {
        let refused = || Err(ViewRefused(self.class.clone()));
        if self.class.is_unbuildable() || self.class == StatusClass::NoSnapshot {
            return refused();
        }
        let (Some(snapshot), Some(doc)) = (self.status.snapshot.as_ref(), self.render()) else {
            return refused();
        };
        Ok(CommittedView {
            schema: snapshot.schema.clone(),
            doc,
            meta: ViewMeta {
                title: project_title(self.project.folder().dir()),
                dialect: self.status.dialect(),
                build: build_info_of(&self.class, &self.status),
            },
        })
    }
}

/// A project's title: its folder's name (the whole path when it has none).
pub fn project_title(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir.to_string_lossy().into_owned())
}
