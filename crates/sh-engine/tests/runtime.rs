//! U7 runtime tests that need no Docker: public-API behavior of discovery,
//! image trust and sandbox configuration.

use std::time::Duration;

use sh_engine::discovery::{EndpointSource, gate, resolve_endpoint};
use sh_engine::sandbox::{LABEL_APP, LABEL_SESSION, build_container_config};
use sh_engine::{
    DiscoveryEnv, DockerRuntime, EngineConfig, EngineError, EngineStatus, ImageDecision,
    ImageTrust, SandboxSpec, ServerDialect, TrustStore, decide_image, default_image,
};
use uuid::Uuid;

#[test]
fn untrusted_override_needs_trust_without_any_pull() {
    // decide_image is pure: it takes no Docker client, so it cannot pull.
    let mut trust = ImageTrust::new();
    let d = decide_image(
        ServerDialect::MySql,
        Some("percona/percona-server:8.4"),
        "repo-a",
        &trust,
    )
    .unwrap();
    let err = d.into_image().unwrap_err();
    assert!(
        matches!(err, EngineError::NeedsTrust { ref image, .. } if image == "percona/percona-server:8.4")
    );

    trust.trust("repo-a", "percona/percona-server:8.4");
    assert!(trust.is_trusted("repo-a", "percona/percona-server:8.4"));
    assert!(matches!(
        decide_image(
            ServerDialect::MySql,
            Some("percona/percona-server:8.4"),
            "repo-a",
            &trust
        )
        .unwrap(),
        ImageDecision::Override(_)
    ));
    // The value changed in schemahouse.toml: ask again.
    assert!(matches!(
        decide_image(
            ServerDialect::MySql,
            Some("percona/percona-server:8.0"),
            "repo-a",
            &trust
        )
        .unwrap(),
        ImageDecision::NeedsTrust { .. }
    ));
}

#[test]
fn every_dialect_sandbox_config_is_isolated() {
    for dialect in ServerDialect::ALL {
        let mut spec =
            SandboxSpec::for_default_image(default_image(dialect), Uuid::new_v4(), 256 << 20);
        spec.limits.memory_bytes = 2048 << 20;
        let cfg = build_container_config(&spec).unwrap();
        let hc = cfg.host_config.as_ref().unwrap();
        assert_eq!(hc.network_mode.as_deref(), Some("none"), "{dialect:?}");
        assert!(hc.binds.is_none() && hc.mounts.is_none(), "{dialect:?}");
        assert!(hc.port_bindings.is_none(), "{dialect:?}");
        assert_eq!(hc.privileged, Some(false), "{dialect:?}");
        assert!(hc.storage_opt.is_none(), "{dialect:?}");
        assert!(hc.memory.is_some() && hc.nano_cpus.is_some() && hc.pids_limit.is_some());
        let labels = cfg.labels.as_ref().unwrap();
        assert!(labels.contains_key(LABEL_APP) && labels.contains_key(LABEL_SESSION));
    }
}

#[test]
fn ssh_context_is_not_ready_until_opt_in() {
    let home = tempfile::tempdir().unwrap();
    let config_dir = home.path().join(".docker");
    let meta_dir = config_dir
        .join("contexts")
        .join("meta")
        .join(sh_engine::discovery::context_dir_name("buildbox"));
    std::fs::create_dir_all(&meta_dir).unwrap();
    std::fs::write(
        config_dir.join("config.json"),
        r#"{"currentContext":"buildbox"}"#,
    )
    .unwrap();
    std::fs::write(
        meta_dir.join("meta.json"),
        r#"{"Name":"buildbox","Endpoints":{"docker":{"Host":"ssh://dev@buildbox"}}}"#,
    )
    .unwrap();
    let env = DiscoveryEnv {
        home: Some(home.path().to_path_buf()),
        vars: Default::default(),
    };
    let ep = resolve_endpoint(&env).unwrap();
    assert_eq!(
        ep.source,
        EndpointSource::ConfigContext {
            name: "buildbox".into()
        }
    );
    assert!(gate(&ep, &EngineConfig::default()).is_err());
    assert!(
        gate(
            &ep,
            &EngineConfig {
                allow_remote: true,
                ..Default::default()
            }
        )
        .is_ok()
    );
}

#[tokio::test]
async fn ssh_context_status_is_remote_not_allowed() {
    let env = DiscoveryEnv {
        home: None,
        vars: [("DOCKER_HOST".to_string(), "ssh://dev@buildbox".to_string())].into(),
    };
    let status = DockerRuntime::status(
        &env,
        &EngineConfig {
            ping_timeout: Duration::from_secs(2),
            ..Default::default()
        },
    )
    .await;
    assert!(
        matches!(status, EngineStatus::RemoteNotAllowed { .. }),
        "{status:?}"
    );
}
