//! Shared helpers for the sh-pipeline project tests. Fixtures are always
//! copied into a temp dir before anything is written.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sh_model::DiagramDoc;
use sh_project::testing::FakeEngine;
use sh_project::{
    BuildMode, CancelToken, OpenOptions, OpenOutcome, OpenedProject, ParseOnlyPolicy, TrustPrefs,
    build, open_with,
};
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

    pub fn diagram(&self) -> DiagramDoc {
        DiagramDoc::from_toml_str(&std::fs::read_to_string(self.diagram_path()).unwrap()).unwrap()
    }

    pub fn write_diagram(&self, doc: &DiagramDoc) {
        std::fs::write(self.diagram_path(), doc.to_toml_string()).unwrap();
    }

    /// The app's interactive open, with this folder trusted.
    pub fn open_trusted(&self) -> (OpenedProject, TrustPrefs) {
        let mut prefs = TrustPrefs::new();
        let o = self.open(&prefs);
        prefs.trust_folder(o.project.key());
        (self.open(&prefs), prefs)
    }

    pub fn open(&self, prefs: &TrustPrefs) -> OpenedProject {
        match open_with(
            &self.migrations(),
            &default_registry(),
            prefs,
            &self.options(),
        )
        .unwrap()
        {
            OpenOutcome::Opened(o) => *o,
            other => panic!("expected an opened project, got {other:?}"),
        }
    }

    /// A parse-only first build saved with the canonical placer: the three
    /// SchemaHouse files exist afterwards.
    pub fn first_build(&self) {
        let (o, prefs) = self.open_trusted();
        let registry = default_registry();
        let dialect = o.status.dialect().expect("dialect");
        let plan = o
            .project
            .plan_build(&registry, o.status.doc.as_ref(), dialect, &prefs)
            .expect("gates");
        let result = run(build(
            &plan.input,
            BuildMode::ParseOnly,
            &FakeEngine::default(),
            &CancelToken::new(),
            |_| {},
        ))
        .expect("build");
        o.project
            .save_first_build(
                None,
                &result,
                &sh_pipeline::canonical_placer(),
                ParseOnlyPolicy::KeepExecuted,
            )
            .unwrap();
    }

    pub fn add_migration(&self, name: &str, up: &str) -> PathBuf {
        let path = self.migrations().join(name);
        std::fs::write(&path, mig(up)).unwrap();
        path
    }

    /// Every file under the project root with its bytes.
    pub fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        collect_files(&self.root(), &mut out);
        out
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
