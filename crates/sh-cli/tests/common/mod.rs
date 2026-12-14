//! Shared helpers for the `schemahouse-cli` end-to-end tests: fixtures are
//! copied into a temp dir, the committed files are produced in process
//! through `sh-pipeline` (the app's path), and the built binary runs
//! against them.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sh_model::{DiagramDoc, Dialect};
use sh_pipeline::{
    CommittedStatus, EngineSettings, MaintainOptions, MaintainOutcome, ReadStatus, build_and_apply,
    read_status,
};
use sh_project::{CancelToken, OpenOptions, TrustPrefs};
use sh_sources::default_registry;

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

/// A temp copy of `fixtures/<name>`: `<tmp>/proj` with a `.git` folder,
/// migrations in `db/migrations`.
pub struct TempProject {
    pub tmp: tempfile::TempDir,
}

impl TempProject {
    pub fn fixture(name: &str) -> Self {
        let p = TempProject {
            tmp: tempfile::tempdir().unwrap(),
        };
        copy_dir(&repo_root().join("fixtures").join(name), &p.root());
        std::fs::create_dir_all(p.root().join(".git")).unwrap();
        p
    }

    /// The fixture with a `schemahouse.toml` as the app creates it (no
    /// snapshot yet).
    pub fn created(name: &str, dialect: Option<Dialect>) -> Self {
        let p = Self::fixture(name);
        p.write_diagram(&DiagramDoc::new("dbmate", dialect));
        p
    }

    /// The fixture created and built once through the pipeline (SQLite
    /// fixtures run in process, no Docker).
    pub fn built(name: &str) -> Self {
        let p = Self::created(name, None);
        let out = p.pipeline_build(&MaintainOptions::default());
        assert!(matches!(out, MaintainOutcome::Written { .. }), "{out:?}");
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

    pub fn diagram_path(&self) -> PathBuf {
        self.migrations().join("schemahouse.toml")
    }

    pub fn snapshot_path(&self) -> PathBuf {
        self.migrations().join("schemahouse.snapshot.json")
    }

    pub fn mirror_path(&self) -> PathBuf {
        self.migrations().join("schemahouse.dbml")
    }

    pub fn diagram(&self) -> DiagramDoc {
        DiagramDoc::from_toml_str(&std::fs::read_to_string(self.diagram_path()).unwrap()).unwrap()
    }

    pub fn write_diagram(&self, doc: &DiagramDoc) {
        std::fs::write(self.diagram_path(), doc.to_toml_string()).unwrap();
    }

    pub fn add_migration(&self, name: &str, up: &str) -> PathBuf {
        let path = self.migrations().join(name);
        std::fs::write(&path, mig(up)).unwrap();
        path
    }

    /// The committed status as `sh-pipeline` reads it.
    pub fn committed(&self) -> CommittedStatus {
        match read_status(&self.migrations(), &default_registry(), &self.options()).unwrap() {
            ReadStatus::Opened(s) => *s,
            other => panic!("expected an opened project, got {other:?}"),
        }
    }

    /// The app's Run then Apply, called directly (folder trusted, the real
    /// engines without Docker access off this machine).
    pub fn pipeline_build(&self, options: &MaintainOptions) -> MaintainOutcome {
        let c = self.committed();
        let mut prefs = TrustPrefs::new();
        prefs.trust_folder(c.project.key());
        let doc = c.document();
        run(build_and_apply(
            &c,
            doc.as_ref(),
            &default_registry(),
            &prefs,
            options,
            &EngineSettings::app(uuid::Uuid::nil(), false),
            &CancelToken::new(),
            |_| {},
        ))
    }

    /// Every file under the project root with its bytes.
    pub fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        collect_files(&self.root(), &mut out);
        out
    }

    /// Runs `schemahouse-cli` with `args` in the temp dir.
    pub fn cli(&self, args: &[&str]) -> Run {
        cli_in(self.tmp.path(), args, &[])
    }
}

fn collect_files(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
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

pub fn run<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

pub fn path_str(p: &Path) -> &str {
    p.to_str().expect("a UTF-8 temp path")
}

/// One finished `schemahouse-cli` run.
#[derive(Debug)]
pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    fn of(out: Output) -> Self {
        Run {
            code: out.status.code().expect("exited normally"),
            stdout: String::from_utf8(out.stdout).expect("UTF-8 stdout"),
            stderr: String::from_utf8(out.stderr).expect("UTF-8 stderr"),
        }
    }

    /// Both streams.
    pub fn all(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

/// Runs `schemahouse-cli` in `dir` with `args` and extra environment.
pub fn cli_in(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_schemahouse-cli"));
    cmd.current_dir(dir).args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    Run::of(cmd.output().expect("schemahouse-cli runs"))
}
