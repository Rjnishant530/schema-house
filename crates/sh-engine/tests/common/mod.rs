//! Shared helpers for the driver tests.
//!
//! sh-engine does not depend on sh-sources (where the dbmate adapter lives),
//! so `dbmate_units` extracts the `-- migrate:up` sections itself: enough of
//! dbmate's format for fixtures.

#![allow(dead_code)]

use std::path::PathBuf;

use sh_engine::reaper::list_schemahouse_containers;
use sh_engine::sandbox::LABEL_SESSION;
use sh_engine::{DiscoveryEnv, DockerRuntime, EngineConfig};
use sh_model::{ApplyScript, QualifiedName, SchemaModel};
use uuid::Uuid;

/// Docker tests run only with `SCHEMAHOUSE_DOCKER_TESTS=1`.
pub fn enabled() -> bool {
    std::env::var("SCHEMAHOUSE_DOCKER_TESTS").as_deref() == Ok("1")
}

/// A connected runtime with a fresh session id.
pub async fn runtime() -> DockerRuntime {
    DockerRuntime::connect(
        &DiscoveryEnv::from_process(),
        &EngineConfig::default(),
        Uuid::new_v4(),
    )
    .await
    .expect("Docker must be running for SCHEMAHOUSE_DOCKER_TESTS=1")
}

/// Ids of the containers labelled with `rt`'s session.
pub async fn session_containers(rt: &DockerRuntime) -> Vec<String> {
    let session = rt.session_id().to_string();
    list_schemahouse_containers(rt.docker())
        .await
        .unwrap()
        .into_iter()
        .filter(|c| {
            c.labels
                .as_ref()
                .and_then(|l| l.get(LABEL_SESSION))
                .is_some_and(|s| *s == session)
        })
        .filter_map(|c| c.id)
        .collect()
}

pub fn qn(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// `-- migrate:up` sections of `fixtures/<fixture>/db/migrations/*.sql`, in
/// file-name order; `transaction:false` on the marker line clears
/// `transactional`. Unit ids are the file names.
pub fn dbmate_units(fixture: &str) -> Vec<ApplyScript> {
    let dir = repo_root()
        .join("fixtures")
        .join(fixture)
        .join("db/migrations");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "sql"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| {
            let text = std::fs::read_to_string(p).unwrap();
            let id = p.file_name().unwrap().to_string_lossy().into_owned();
            let (sql, transactional) = up_section(&text);
            ApplyScript::new(id, sql, transactional)
        })
        .collect()
}

pub fn up_section(text: &str) -> (String, bool) {
    let text = sh_model::strip_bom(text);
    let mut out = String::new();
    let mut inside = false;
    let mut transactional = true;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some(opts) = trimmed.strip_prefix("-- migrate:up") {
            inside = true;
            transactional = !opts.contains("transaction:false");
            continue;
        }
        if trimmed.starts_with("-- migrate:down") {
            inside = false;
            continue;
        }
        if inside {
            out.push_str(line);
        }
    }
    (out, transactional)
}

/// Compare `model` with `tests/golden/<name>.json`; rewrite the golden when
/// `SCHEMAHOUSE_UPDATE_GOLDEN=1`.
pub fn assert_golden(name: &str, model: &SchemaModel) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{name}.json"));
    let actual = serde_json::to_string_pretty(&model.normalized()).unwrap() + "\n";
    if std::env::var("SCHEMAHOUSE_UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "missing golden {} ({e}); run with SCHEMAHOUSE_UPDATE_GOLDEN=1",
            path.display()
        )
    });
    let expected = expected.replace("\r\n", "\n");
    if expected != actual {
        let diff_at = expected
            .lines()
            .zip(actual.lines())
            .position(|(a, b)| a != b)
            .unwrap_or(0);
        panic!(
            "golden {name} differs at line {}:\n expected: {:?}\n actual:   {:?}\n(set SCHEMAHOUSE_UPDATE_GOLDEN=1 to accept)",
            diff_at + 1,
            expected.lines().nth(diff_at),
            actual.lines().nth(diff_at),
        );
    }
}
