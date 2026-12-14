//! U7 Docker integration tests (KTD16): `#[ignore]` by default and a no-op
//! unless `SCHEMAHOUSE_DOCKER_TESTS=1`.
//!
//! Run: `SCHEMAHOUSE_DOCKER_TESTS=1 cargo test -p sh-engine -- --ignored`
//!
//! Tests share one lock so the reaper test cannot remove a container another
//! test in this binary is still using.

mod common;

use common::{enabled, runtime, session_containers};
use std::time::Duration;

use sh_engine::exec::DiskWatch;
use sh_engine::{
    DockerRuntime, EngineError, ExecRequest, ImageRef, ReadinessProbe, SandboxContainer,
    SandboxSpec, ServerDialect, default_image,
};
use tokio::sync::Mutex;

static DOCKER_LOCK: Mutex<()> = Mutex::const_new(());

const MIB: u64 = 1024 * 1024;

async fn pg_image(rt: &DockerRuntime) -> ImageRef {
    let image = default_image(ServerDialect::Postgres).image_ref();
    rt.ensure_image(&image, |_| {})
        .await
        .expect("pull postgres");
    image
}

fn pg_spec(rt: &DockerRuntime, data_cap: u64) -> SandboxSpec {
    let mut spec = SandboxSpec::for_default_image(
        default_image(ServerDialect::Postgres),
        rt.session_id(),
        data_cap,
    );
    spec.env
        .push(("POSTGRES_PASSWORD".into(), "throwaway-test".into()));
    spec
}

fn pg_ready_probe() -> ReadinessProbe {
    ReadinessProbe::new(
        [
            "pg_isready",
            "-h",
            "127.0.0.1",
            "-p",
            "5432",
            "-U",
            "postgres",
            "-d",
            "postgres",
        ],
        Duration::from_secs(90),
    )
}

fn psql_file(path: &str) -> ExecRequest {
    ExecRequest::new(
        [
            "psql",
            "-X",
            "-q",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            "postgres",
            "-d",
            "postgres",
            "-f",
            path,
        ],
        Duration::from_secs(60),
    )
    .user("postgres")
    .env("PGCLIENTENCODING", "UTF8")
    .env("LC_MESSAGES", "C")
}

async fn container_exists(rt: &DockerRuntime, id: &str) -> bool {
    rt.docker().inspect_container(id, None).await.is_ok()
}

async fn started_pg(rt: &DockerRuntime, data_cap: u64) -> SandboxContainer {
    pg_image(rt).await;
    rt.start_sandbox(&pg_spec(rt, data_cap))
        .await
        .expect("start sandbox")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn postgres_lifecycle_ready_then_migrate_then_remove() {
    if !enabled() {
        return;
    }
    let _guard = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let c = started_pg(&rt, 256 * MIB).await;

    // The sandbox is really isolated.
    let info = rt.docker().inspect_container(c.id(), None).await.unwrap();
    let hc = info.host_config.unwrap();
    assert_eq!(hc.network_mode.as_deref(), Some("none"));
    assert_eq!(hc.privileged, Some(false));
    assert!(hc.binds.unwrap_or_default().is_empty());
    let nets = c
        .exec_checked(&ExecRequest::new(
            ["ls", "/sys/class/net"],
            Duration::from_secs(10),
        ))
        .await
        .unwrap();
    assert_eq!(nets.stdout.trim(), "lo", "only loopback inside the sandbox");

    // Readiness over TCP loopback, then the very first migration must work
    // (a socket probe could pass during the init-time temporary server).
    let report = c.wait_ready(&pg_ready_probe()).await.expect("ready");
    assert!(report.attempts >= 1);
    let path = c
        .upload_script(
            "0001_init.sql",
            "\u{feff}CREATE TABLE users (id bigint PRIMARY KEY, name text NOT NULL);\n\
             COMMENT ON TABLE users IS 'línea uno';\n"
                .as_bytes(),
        )
        .await
        .unwrap();
    assert_eq!(path, "/tmp/0001_init.sql");
    c.exec_checked(&psql_file(&path))
        .await
        .expect("first migration after ready");

    // Exit code and stderr of a failing unit are captured separately.
    let bad = c
        .upload_script("0002_bad.sql", b"SELEC 1;\n")
        .await
        .unwrap();
    let out = c.exec(&psql_file(&bad)).await.unwrap();
    assert_eq!(out.exit_code, Some(3), "psql ON_ERROR_STOP exit code");
    assert!(out.stderr.contains("syntax error"), "{}", out.stderr);
    match out.into_result() {
        Err(EngineError::ExecFailed {
            exit_code, stderr, ..
        }) => {
            assert_eq!(exit_code, Some(3));
            assert!(
                stderr.contains("0002_bad.sql"),
                "file context kept: {stderr}"
            );
        }
        other => panic!("{other:?}"),
    }

    let q = c
        .exec_checked(
            &ExecRequest::new(
                [
                    "psql",
                    "-X",
                    "-At",
                    "-U",
                    "postgres",
                    "-d",
                    "postgres",
                    "-c",
                    "SELECT count(*) FROM users",
                ],
                Duration::from_secs(30),
            )
            .user("postgres"),
        )
        .await
        .unwrap();
    assert_eq!(q.stdout.trim(), "0");

    let id = c.id().to_string();
    c.remove().await.unwrap();
    assert!(!container_exists(&rt, &id).await);
    assert!(session_containers(&rt).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn unit_timeout_returns_timeout_and_container_is_removed() {
    if !enabled() {
        return;
    }
    let _guard = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let c = started_pg(&rt, 128 * MIB).await;
    let started = std::time::Instant::now();
    let err = c
        .exec(&ExecRequest::new(["sleep", "60"], Duration::from_secs(2)))
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Timeout { .. }), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(20));
    let id = c.id().to_string();
    c.remove().await.unwrap();
    assert!(!container_exists(&rt, &id).await);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn migration_writing_past_tmpfs_cap_is_disk_limit_exceeded() {
    if !enabled() {
        return;
    }
    let _guard = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let c = started_pg(&rt, 96 * MIB).await;
    c.wait_ready(&pg_ready_probe()).await.expect("ready");
    let path = c
        .upload_script(
            "0001_fill.sql",
            b"CREATE TABLE fill AS SELECT g AS id, repeat(md5(g::text), 40) AS pad \
              FROM generate_series(1, 400000) AS g;\n",
        )
        .await
        .unwrap();
    let err = c.exec_checked(&psql_file(&path)).await.unwrap_err();
    assert!(
        matches!(err, EngineError::DiskLimitExceeded { .. }),
        "expected disk limit, got {err:?}"
    );
    c.remove().await.unwrap();
    assert!(session_containers(&rt).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn writable_layer_watch_aborts_above_threshold() {
    if !enabled() {
        return;
    }
    let _guard = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let c = started_pg(&rt, 128 * MIB).await;
    let before = c.writable_layer_size().await.unwrap();
    let limit = before + 40 * MIB;
    let req = ExecRequest::new(
        [
            "sh",
            "-c",
            "for i in $(seq 1 40); do dd if=/dev/zero of=/var/tmp/f$i bs=1M count=5 2>/dev/null; sleep 0.3; done",
        ],
        Duration::from_secs(60),
    )
    .disk_watch(DiskWatch {
        limit_bytes: limit,
        interval: Duration::from_millis(500),
    });
    let err = c.exec(&req).await.unwrap_err();
    match err {
        EngineError::DiskLimitExceeded {
            limit_bytes,
            used_bytes,
            ..
        } => {
            assert_eq!(limit_bytes, Some(limit));
            assert!(used_bytes.unwrap() > limit);
        }
        other => panic!("expected disk limit, got {other:?}"),
    }
    assert!(matches!(
        c.check_disk(limit).await,
        Err(EngineError::DiskLimitExceeded { .. })
    ));
    c.remove().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn reaper_removes_stale_session_containers() {
    if !enabled() {
        return;
    }
    let _guard = DOCKER_LOCK.lock().await;
    let crashed = runtime().await;
    let c = started_pg(&crashed, 128 * MIB).await;
    let stale_id = c.id().to_string();
    // Simulate a crash: the guard never runs.
    std::mem::forget(c);

    let next_launch = runtime().await;
    assert_ne!(next_launch.session_id(), crashed.session_id());
    let mine = started_pg(&next_launch, 128 * MIB).await;

    let report = next_launch.reap_orphans(Duration::ZERO).await.unwrap();
    assert!(report.removed.contains(&stale_id), "{report:?}");
    assert!(!report.removed.iter().any(|id| id == mine.id()));
    assert!(!container_exists(&next_launch, &stale_id).await);
    assert!(
        container_exists(&next_launch, mine.id()).await,
        "current session spared"
    );
    mine.remove().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn drop_guard_removes_container() {
    if !enabled() {
        return;
    }
    let _guard = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let c = started_pg(&rt, 128 * MIB).await;
    let id = c.id().to_string();
    drop(c);
    let mut gone = false;
    for _ in 0..60 {
        if !container_exists(&rt, &id).await {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(gone, "drop guard should remove {id}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn unreachable_registry_is_image_unavailable_offline() {
    if !enabled() {
        return;
    }
    let _guard = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    // `.invalid` never resolves (RFC 2606), like a registry while offline.
    let image = ImageRef::parse("registry.schemahouse.invalid/none/db:1").unwrap();
    let err = rt.ensure_image(&image, |_| {}).await.unwrap_err();
    assert!(
        matches!(err, EngineError::ImageUnavailableOffline { .. }),
        "{err:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn readiness_fails_fast_when_container_exits() {
    if !enabled() {
        return;
    }
    let _guard = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    pg_image(&rt).await;
    // No POSTGRES_PASSWORD: the official entrypoint refuses to start.
    let mut spec = pg_spec(&rt, 128 * MIB);
    spec.env.clear();
    let c = rt.start_sandbox(&spec).await.unwrap();
    let started = std::time::Instant::now();
    let err = c.wait_ready(&pg_ready_probe()).await.unwrap_err();
    assert!(
        matches!(err, EngineError::StartFailed { ref detail } if detail.contains("exited")),
        "{err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(60));
    c.remove().await.unwrap();
}
