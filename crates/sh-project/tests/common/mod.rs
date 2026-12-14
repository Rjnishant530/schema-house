//! Shared helpers for the U11 project-service tests. Fixtures are always
//! copied into a temp dir before anything is written.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use sh_model::{Column, Dialect, ForeignKey, Index, PrimaryKey, QualifiedName, SchemaModel, Table};
use sh_project::testing::FakeEngine;
use sh_project::{
    BuildMode, BuildResult, CancelToken, InspectMode, OpenOptions, OpenOutcome, OpenedProject,
    Project, ProjectStatus, TrustPrefs, build, open_with, open_with_mode,
};
use sh_sources::{Registry, default_registry};

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let to = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), &to).unwrap();
        }
    }
}

/// A temp copy of a project: `<tmp>/proj` with a `.git` folder (so the
/// repo bound and `.env` search work), migrations in `db/migrations`.
pub struct TempProject {
    pub tmp: tempfile::TempDir,
}

impl TempProject {
    /// Copy of `fixtures/<name>`.
    pub fn fixture(name: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let p = TempProject { tmp };
        copy_dir(&repo_root().join("fixtures").join(name), &p.root());
        std::fs::create_dir_all(p.root().join(".git")).unwrap();
        p
    }

    /// An empty dbmate-style project with the given files (paths relative to
    /// the project root).
    pub fn with_files(files: &[(&str, &str)]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let p = TempProject { tmp };
        std::fs::create_dir_all(p.root().join(".git")).unwrap();
        std::fs::create_dir_all(p.migrations()).unwrap();
        for (name, text) in files {
            let path = p.root().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        p
    }

    pub fn root(&self) -> PathBuf {
        self.tmp.path().join("proj")
    }

    pub fn migrations(&self) -> PathBuf {
        self.root().join("db/migrations")
    }

    pub fn options(&self) -> OpenOptions {
        OpenOptions {
            home: Some(self.tmp.path().to_path_buf()),
        }
    }

    pub fn open(&self, prefs: &TrustPrefs) -> OpenedProject {
        self.open_path(&self.migrations(), prefs)
    }

    pub fn open_path(&self, path: &Path, prefs: &TrustPrefs) -> OpenedProject {
        let registry = default_registry();
        match open_with(path, &registry, prefs, &self.options()).unwrap() {
            OpenOutcome::Opened(o) => *o,
            other => panic!("expected an opened project, got {other:?}"),
        }
    }

    /// Opens the migrations folder without writing anything (KTD3 of the
    /// viewer/CLI plan: no conflict backups).
    pub fn open_read_only(&self, prefs: &TrustPrefs) -> OpenedProject {
        let registry = default_registry();
        match open_with_mode(
            &self.migrations(),
            &registry,
            prefs,
            &self.options(),
            InspectMode::ReadOnly,
        )
        .unwrap()
        {
            OpenOutcome::Opened(o) => *o,
            other => panic!("expected an opened project, got {other:?}"),
        }
    }

    /// Every file under the project root with its bytes, to prove a step
    /// wrote nothing.
    pub fn files(&self) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut out = std::collections::BTreeMap::new();
        collect_files(&self.root(), &mut out);
        out
    }

    pub fn add_migration(&self, name: &str, up: &str) -> PathBuf {
        let path = self.migrations().join(name);
        std::fs::write(&path, mig(up)).unwrap();
        path
    }

    pub fn diagram_text(&self) -> String {
        std::fs::read_to_string(self.migrations().join("schemahouse.toml")).unwrap()
    }

    pub fn snapshot_text(&self) -> String {
        std::fs::read_to_string(self.migrations().join("schemahouse.snapshot.json")).unwrap()
    }
}

fn collect_files(dir: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            collect_files(&entry.path(), out);
        } else {
            out.insert(entry.path(), std::fs::read(entry.path()).unwrap());
        }
    }
}

/// A dbmate migration file body.
pub fn mig(up: &str) -> String {
    format!("-- migrate:up\n{up}\n\n-- migrate:down\nSELECT 1;\n")
}

pub fn qn(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

pub fn table(schema: &str, name: &str, cols: &[&str]) -> Table {
    let mut t = Table::new(qn(schema, name));
    for c in cols {
        t.columns.push(Column::new(*c, "integer"));
    }
    if let Some(first) = cols.first() {
        t.primary_key = Some(PrimaryKey {
            name: None,
            columns: vec![first.to_string()],
        });
    }
    t
}

pub fn schema_of(tables: Vec<Table>) -> SchemaModel {
    let mut s = SchemaModel::new();
    for t in tables {
        s.insert_table(t);
    }
    s
}

pub fn with_fk(mut t: Table, col: &str, to: QualifiedName) -> Table {
    t.foreign_keys.push(ForeignKey {
        name: None,
        columns: vec![col.into()],
        referenced_table: to,
        referenced_columns: vec!["id".into()],
        on_delete: Default::default(),
        on_update: Default::default(),
    });
    t
}

pub fn with_index(mut t: Table, name: &str, col: &str) -> Table {
    t.indexes.push(Index {
        name: name.into(),
        columns: vec![col.into()],
        unique: false,
        method: None,
        predicate: None,
    });
    t
}

/// Runs a gated build of `project` against a fake engine returning `schema`.
pub fn fake_build(
    project: &Project,
    status: &ProjectStatus,
    prefs: &TrustPrefs,
    schema: SchemaModel,
) -> BuildResult {
    let registry = default_registry();
    let dialect = status.dialect().expect("dialect resolved");
    let plan = project
        .plan_build(&registry, status.doc.as_ref(), dialect, prefs)
        .expect("gates pass");
    run(build(
        &plan.input,
        BuildMode::Auto,
        &FakeEngine::new(schema),
        &CancelToken::new(),
        |_| {},
    ))
    .expect("build")
}

/// A parse-only build (no gates needed: nothing executes, but we go
/// through the plan anyway to get the input).
pub fn parse_only_build(
    project: &Project,
    status: &ProjectStatus,
    prefs: &TrustPrefs,
) -> BuildResult {
    let registry = default_registry();
    let dialect = status.dialect().expect("dialect resolved");
    let plan = project
        .plan_build(&registry, status.doc.as_ref(), dialect, prefs)
        .expect("gates pass");
    run(build(
        &plan.input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &CancelToken::new(),
        |_| {},
    ))
    .expect("parse-only build")
}

pub fn run<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

pub fn registry() -> Registry {
    default_registry()
}

/// Rewrites every file under `dir` (recursively) with CRLF line endings,
/// like a Windows checkout with `core.autocrlf=true`.
pub fn to_crlf(dir: &Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            to_crlf(&path);
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let lf = text.replace("\r\n", "\n");
        std::fs::write(&path, lf.replace('\n', "\r\n")).unwrap();
    }
}

pub fn pg() -> Dialect {
    Dialect::PostgreSql
}
