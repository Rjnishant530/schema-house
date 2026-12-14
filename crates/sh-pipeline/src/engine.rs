//! Engine construction and container cleanup shared by the app and
//! `schemahouse-cli` (KTD6): which builds need Docker, the session engine a
//! build runs on, and removing the containers a session left behind.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use sh_engine::sandbox::LABEL_SESSION;
use sh_engine::{DiscoveryEnv, DockerRuntime, EngineConfig, ReapReport, SessionOptions};
use sh_model::Dialect;
use sh_project::{BuildEngine, BuildMode, SessionEngine};
use uuid::Uuid;

/// Whether a build of `dialect` in `mode` needs a Docker connection.
pub fn needs_docker(dialect: Dialect, mode: BuildMode) -> bool {
    mode == BuildMode::Auto && sh_engine::drivers::server_dialect(dialect).is_some()
}

/// Makes the engine a build runs on, after every gate passed.
pub trait EngineFactory: Sync {
    type Engine: BuildEngine;

    fn engine(
        &self,
        dialect: Dialect,
        mode: BuildMode,
        options: SessionOptions,
    ) -> impl Future<Output = Self::Engine> + Send;
}

/// Who starts the containers: the app, or `schemahouse-cli` with the time
/// after which its containers are left over (unix seconds; see
/// `sh_engine::reaper`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    App,
    Cli { deadline: i64 },
}

/// The real engines: in-process SQLite and parse-only builds, Docker
/// otherwise, with containers labelled with `session_id` (and the CLI's
/// owner and deadline).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineSettings {
    pub session_id: Uuid,
    /// Allow a remote Docker endpoint (the app's preference, the CLI's
    /// `--allow-remote-docker`).
    pub allow_remote: bool,
    pub owner: Owner,
}

impl EngineSettings {
    /// The app's engines.
    pub fn app(session_id: Uuid, allow_remote: bool) -> Self {
        EngineSettings {
            session_id,
            allow_remote,
            owner: Owner::App,
        }
    }

    fn config(&self) -> EngineConfig {
        EngineConfig {
            allow_remote: self.allow_remote,
            ..EngineConfig::default()
        }
    }
}

impl EngineFactory for EngineSettings {
    type Engine = SessionEngine;

    async fn engine(
        &self,
        dialect: Dialect,
        mode: BuildMode,
        options: SessionOptions,
    ) -> SessionEngine {
        if !needs_docker(dialect, mode) {
            return SessionEngine::without_docker(options);
        }
        let docker = DockerRuntime::connect(
            &DiscoveryEnv::from_process(),
            &self.config(),
            self.session_id,
        )
        .await
        .map(|rt| match self.owner {
            Owner::App => rt,
            Owner::Cli { deadline } => rt.with_cli_deadline(deadline),
        });
        SessionEngine::new(docker, options)
    }
}

/// A Docker connection for cleanup, with the app's engine configuration.
async fn connect(session_id: Uuid, allow_remote: bool) -> Result<DockerRuntime, String> {
    DockerRuntime::connect(
        &DiscoveryEnv::from_process(),
        &EngineSettings::app(session_id, allow_remote).config(),
        session_id,
    )
    .await
    .map_err(|e| e.to_string())
}

/// How often (every 100 ms) the sweep re-lists until the session's
/// containers are gone.
const SWEEP_CONFIRM_POLLS: usize = 50;

/// Whether a container's labels mark it as SchemaHouse's and `session_id`'s
/// (the inverse of the startup reaper's selection, which spares them).
pub fn is_own_session(labels: Option<&HashMap<String, String>>, session_id: Uuid) -> bool {
    sh_engine::reaper::has_app_label(labels)
        && labels
            .and_then(|l| l.get(LABEL_SESSION))
            .is_some_and(|v| *v == session_id.to_string())
}

/// Force-removes every container labelled with `session_id`, then waits
/// until Docker has let go of them. Returns how many were removed.
pub async fn sweep_session(session_id: Uuid, allow_remote: bool) -> Result<usize, String> {
    let rt = connect(session_id, allow_remote).await?;
    let own = || async {
        sh_engine::reaper::list_schemahouse_containers(rt.docker())
            .await
            .map(|list| {
                list.into_iter()
                    .filter(|c| is_own_session(c.labels.as_ref(), session_id))
                    .filter_map(|c| c.id)
                    .collect::<Vec<_>>()
            })
            .map_err(|e| e.to_string())
    };
    let mut removed = 0;
    for id in own().await? {
        match sh_engine::reaper::force_remove(rt.docker(), &id).await {
            Ok(()) => removed += 1,
            Err(e) => tracing::warn!(container = %id, error = %e, "session sweep removal failed"),
        }
    }
    // A removal already in progress (a drop guard's) counts as done above;
    // wait until Docker has really let go of them.
    for _ in 0..SWEEP_CONFIRM_POLLS {
        if own().await?.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(removed)
}

/// The CLI's startup cleanup: removes `schemahouse-cli` containers past
/// their deadline, never the app's (`sh_engine::reaper::select_expired_cli`).
pub async fn reap_expired_cli(allow_remote: bool) -> Result<ReapReport, String> {
    let rt = connect(Uuid::nil(), allow_remote).await?;
    sh_engine::reaper::reap_expired_cli(rt.docker())
        .await
        .map_err(|e| e.to_string())
}
